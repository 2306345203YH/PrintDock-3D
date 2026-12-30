use crate::{Api, ApiError, Shared, anycubic, cloud, devices, now, printer, three_mf};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{Multipart, Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use printer::ams;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path as FsPath, PathBuf},
};
use tempfile::NamedTempFile;
use three_mf::Pick;
use tokio::task::spawn_blocking;
use uuid::Uuid;

const MAX_FILE: u64 = 256 * 1024 * 1024;
pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/library", get(list))
        .route("/api/library/files", post(upload))
        .route("/api/library/files/{key}/plates/{image}", get(preview))
        .route(
            "/api/library/files/{key}/plates/{plate}/selection/{kind}",
            get(pick_layer),
        )
        .route("/api/library/{kind}/{key}/download", get(download))
        .route("/api/library/jobs/{key}/gcode", get(kx_gcode))
        .route("/api/library/presets", post(create_preset))
        .route("/api/library/presets/{key}", put(update_preset))
        .route("/api/library/files/{key}/build", post(build))
        .route("/api/library/jobs/{key}/targets", get(targets))
        .route("/api/library/jobs/{key}/print", post(print))
}

pub fn management() -> Router<Shared> {
    Router::new()
        .route("/api/library/recent", get(list_recent))
        .route("/api/library/recent/{key}", post(import_recent))
}

fn root(s: &Shared) -> PathBuf {
    s.home.join(".local/library")
}
fn id() -> String {
    Uuid::new_v4().simple().to_string()
}
fn path(s: &Shared, entry: &Value) -> Result<PathBuf> {
    let key = entry["id"].as_str().context("缺少文件编号")?;
    ensure!(
        Uuid::parse_str(key)?.simple().to_string() == key,
        "无效的文件编号"
    );
    let suffix = if entry["sliced"].as_bool().context("缺少切片标记")? {
        ".gcode.3mf"
    } else {
        ".3mf"
    };
    Ok(root(s).join(format!("{key}{suffix}")))
}
pub(crate) fn digest(path: &FsPath) -> Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}
fn verify(s: &Shared, entry: &Value) -> Result<PathBuf> {
    let p = path(s, entry)?;
    ensure!(
        entry["sha256"] == digest(&p)?,
        "本机归档已改变，请核对原文件并重新导入"
    );
    Ok(p)
}

pub(crate) fn preview_source(s: &Shared, key: &str) -> Api<(String, PathBuf)> {
    let entry = read(&s.db()?, "files", key)?;
    preview_file(s, &entry)
}

pub(crate) fn job_preview(s: &Shared, key: &str) -> Api<(String, PathBuf)> {
    let entry = artifact(&s.db()?, "jobs", key)?;
    if entry["sliced"] != true || entry["source"] != "generated" || entry["id"] != key {
        return Err(ApiError(409, "找不到该任务生成的切片".into()));
    }
    preview_file(s, &entry)
}

fn preview_file(s: &Shared, entry: &Value) -> Api<(String, PathBuf)> {
    Ok((
        entry["name"].as_str().context("缺少工程名称")?.to_string(),
        verify(s, entry)?,
    ))
}

fn save(db: &Connection, kind: &str, entry: &Value) -> Result<()> {
    db.execute("INSERT INTO library(kind,id,record) VALUES(?,?,?) ON CONFLICT(kind,id) DO UPDATE SET record=excluded.record",
        params![kind,entry["id"].as_str().context("缺少记录编号")?,entry.to_string()])?;
    Ok(())
}
fn read(db: &Connection, kind: &str, key: &str) -> Api<Value> {
    let record: String = db
        .query_row(
            "SELECT record FROM library WHERE kind=? AND id=?",
            [kind, key],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| ApiError(404, "记录不存在，请刷新后重试".into()))?;
    decode_record(kind, &record)
}

fn decode_record(kind: &str, record: &str) -> Api<Value> {
    let mut entry: Value = serde_json::from_str(record)?;
    // Previously generated KX plates used the same checked G-code format, but
    // only offered a download. Never reopen a submitted or imported job.
    const OLD_KX: &str =
        "已用 Kobra X 0.4 mm 配置重新切片。请核对打印板、耗材及颜色，下载 G-code 后在机身打印。";
    if kind == "jobs"
        && entry["kx"] == true
        && entry["u1"] == false
        && entry["machine"] == three_mf::kx::MODEL
        && entry["nozzle"] == "0.4"
        && entry["sliced"] == true
        && entry["status"] == "已切片"
        && entry.get("printer_id") == Some(&Value::Null)
        && entry.get("submitted_at").is_none()
        && entry["id"].is_string()
        && entry["output_id"] == entry["id"]
        && let Some(message) = entry["warning"].as_str().filter(|s| s.contains(OLD_KX))
    {
        entry["warning"] = json!(message.replace(OLD_KX, three_mf::kx::NOTICE));
        entry["printable"] = json!(true);
    }
    // Older jobs only recorded the single-material gate. Re-read slice_info
    // from their verified archive when selecting a printer and again at send.
    if kind == "jobs"
        && entry["status"] == "已切片"
        && entry["tools"].is_null()
        && entry["warning"] == "多耗材或多喷嘴任务请在 Studio 中确认映射后发送。"
        && entry["nozzle"]
            .as_str()
            .is_some_and(|n| matches!(n, "0.2" | "0.4" | "0.6" | "0.8"))
    {
        entry["printable"] = json!(true);
        entry["warning"] = json!("");
    }
    Ok(entry)
}
async fn list(State(s): State<Shared>) -> Api<Json<Value>> {
    let orca = three_mf::u1::executable().is_some();
    let mut result = json!({"files":[],"jobs":[],"presets":[],"studio":devices::studio().is_some(),
        "u1_slicer":orca,"kx_slicer":orca,"u1_beds":three_mf::u1::BED_TYPES,
        "bambu_targets":three_mf::mesh::MODELS});
    let db = s.db()?;
    let mut query = db.prepare("SELECT kind,record FROM library ORDER BY rowid DESC")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let mut item = decode_record(&kind, row.get_ref(1)?.as_str()?)?;
        if kind == "jobs"
            && item["u1"] == true
            && item["bed_type"].is_null()
            && item["sliced"] == true
            && item["id"] == item["output_id"]
        {
            let archive = path(&s, &item)?;
            if archive.is_file() {
                match three_mf::archived_u1_bed(&archive) {
                    Ok(bed) => item
                        .as_object_mut()
                        .context("任务记录无效")?
                        .extend(bed.as_object().context("打印板记录无效")?.clone()),
                    Err(_) => item["warning"] = json!("无法核对旧切片的打印板，请按实物重新切片。"),
                }
            }
        }
        result[&kind]
            .as_array_mut()
            .context("无效的库记录类型")?
            .push(item);
    }
    Ok(Json(result))
}

fn entry(path: &FsPath, name: &str, source: &str, mut info: Value, sliced: bool) -> Result<Value> {
    let meta = json!({"id":id(),"name":name,"source":source,"created_at":now(),"size":path.metadata()?.len(),
        "sha256":digest(path)?,"sliced":sliced});
    info.as_object_mut()
        .context("无效工程信息")?
        .extend(meta.as_object().unwrap().clone());
    Ok(info)
}
fn archive(
    s: &Shared,
    name: &str,
    source: &str,
    tmp: NamedTempFile,
    mesh_hash: Option<String>,
) -> Result<Value> {
    ensure!(
        name.to_ascii_lowercase().ends_with(".3mf")
            && name.chars().count() <= 240
            && !name
                .chars()
                .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c)),
        "请选择有效的 .3mf 文件"
    );
    let mut item = entry(
        tmp.path(),
        name,
        source,
        three_mf::inspect(tmp.path())?,
        false,
    )?;
    if let Some(hash) = mesh_hash {
        item["mesh_sha256"] = json!(hash);
    }
    let mut db = s.db()?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let stored: Option<String> = tx
        .query_row(
            "SELECT record FROM library WHERE kind='files' AND json_extract(record,'$.sha256')=?",
            [item["sha256"].as_str().unwrap()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(record) = stored {
        let prev: Value = serde_json::from_str(&record)?;
        let dest = path(s, &prev)?;
        if !dest.try_exists()? || digest(&dest)? != prev["sha256"] {
            tmp.persist(dest)?;
        }
        return Ok(prev);
    }
    save(&tx, "files", &item)?;
    tmp.persist_noclobber(path(s, &item)?)?;
    tx.commit()?;
    Ok(item)
}
pub fn import(s: &Shared, name: &str, source: &str, reader: impl Read) -> Result<Value> {
    let mut tmp = NamedTempFile::new_in(root(s))?;
    ensure!(
        io::copy(&mut reader.take(MAX_FILE + 1), &mut tmp)? <= MAX_FILE,
        "单个工程最多 256 MB"
    );
    archive(s, name, source, tmp, None)
}
fn upload_model(s: &Shared, name: &str, tmp: NamedTempFile) -> Result<Value> {
    let lower = name.to_ascii_lowercase();
    let stl = lower.ends_with(".stl");
    if !stl && (!lower.ends_with(".3mf") || !three_mf::mesh::is_plain(tmp.path())?) {
        return archive(s, name, "upload", tmp, None);
    }
    ensure!(
        name.chars().count() <= 240
            && !name
                .chars()
                .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c)),
        "模型文件名无效"
    );
    let _guard = s
        .building
        .try_lock()
        .map_err(|_| anyhow::anyhow!("本机正在切片，请稍后导入模型"))?;
    // Studio assigns a fresh UUID on each conversion. Deduplicate the input mesh.
    let hash = digest(tmp.path())?;
    let existing: Option<String> = s.db()?.query_row(
        "SELECT record FROM library WHERE kind='files' AND json_extract(record,'$.mesh_sha256')=?",
        [&hash], |row|row.get(0)
    ).optional()?;
    if let Some(record) = existing {
        let item: Value = serde_json::from_str(&record)?;
        verify(s, &item)?;
        return Ok(item);
    }
    let studio = devices::studio().context("导入裸模型需要安装 Bambu Studio")?;
    let work = tempfile::tempdir_in(root(s))?;
    let project = three_mf::mesh::convert(tmp.path(), work.path(), &studio, stl)?;
    let stem = FsPath::new(name)
        .file_stem()
        .and_then(|v| v.to_str())
        .context("缺少文件名")?;
    let mut converted = NamedTempFile::new_in(root(s))?;
    ensure!(
        io::copy(&mut File::open(project)?.take(MAX_FILE + 1), &mut converted)? <= MAX_FILE,
        "转换后的工程超过 256 MB"
    );
    archive(s, &format!("{stem}.3mf"), "mesh", converted, Some(hash))
}

async fn upload(State(s): State<Shared>, mut form: Multipart) -> Api<Json<Value>> {
    use tokio::io::AsyncWriteExt;
    let Some(mut field) = form.next_field().await? else {
        return Err(ApiError(400, "缺少上传文件".into()));
    };
    if field.name() != Some("file") {
        return Err(ApiError(400, "请选择 3MF 文件".into()));
    }
    let name = field.file_name().context("缺少文件名")?.to_string();
    let tmp = NamedTempFile::new_in(root(&s))?;
    let mut dest = tokio::fs::File::from_std(tmp.as_file().try_clone()?);
    let mut size = 0;
    while let Some(chunk) = field.chunk().await? {
        size += chunk.len() as u64;
        if size > MAX_FILE {
            return Err(ApiError(413, "单个工程最多 256 MB".into()));
        }
        dest.write_all(&chunk).await?;
    }
    dest.flush().await?;
    drop(dest);
    Ok(Json(
        spawn_blocking(move || upload_model(&s, &name, tmp)).await??,
    ))
}

fn recent(s: &Shared) -> Result<Vec<(Value, PathBuf)>> {
    use std::path::{Component, Prefix};
    let config = devices::studio_config()?;
    let library = root(s).canonicalize()?;
    let mut items = Vec::new();
    if let Some(paths) = config["recent_projects"].as_object() {
        for raw in paths.values().filter_map(Value::as_str) {
            let p = PathBuf::from(raw);
            if !p.is_absolute()
                || !matches!(p.components().next(),Some(Component::Prefix(x)) if matches!(x.kind(),Prefix::Disk(_)))
                || !p.extension().is_some_and(|v| v.eq_ignore_ascii_case("3mf"))
                || p.is_symlink()
                || !p.is_file()
                || p.canonicalize()?.starts_with(&library)
            {
                continue;
            }
            let meta = p.metadata()?;
            let modified = meta
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let key = Sha256::digest(format!("{raw}:{modified}:{}", meta.len()));
            items.push((json!({"id":format!("{key:x}"),"name":p.file_name().context("文件名无效")?.to_string_lossy(),"size":meta.len()}),p));
        }
    }
    Ok(items)
}
async fn list_recent(State(s): State<Shared>) -> Api<Json<Vec<Value>>> {
    let items = spawn_blocking(move || recent(&s)).await??;
    Ok(Json(items.into_iter().map(|(item, _)| item).collect()))
}
async fn import_recent(State(s): State<Shared>, Path(key): Path<String>) -> Api<Json<Value>> {
    spawn_blocking(move || {
        let (item, p) = recent(&s)?
            .into_iter()
            .find(|(item, _)| item["id"] == key)
            .ok_or_else(|| ApiError(404, "最近工程已移动或修改，请刷新".into()))?;
        Ok(Json(import(
            &s,
            item["name"].as_str().unwrap(),
            "studio",
            File::open(p)?,
        )?))
    })
    .await?
}
async fn preview(
    State(s): State<Shared>,
    Path((key, image)): Path<(String, String)>,
) -> Api<Response> {
    let number: usize = image
        .strip_suffix(".png")
        .context("预览格式错误")?
        .parse()?;
    let item = read(&s.db()?, "files", &key)?;
    if !item["plates"]
        .as_array()
        .context("缺少盘信息")?
        .iter()
        .any(|p| p["number"] == number && p["thumbnail"] == true)
    {
        return Err(ApiError(404, "该盘没有预览图".into()));
    }
    let p = path(&s, &item)?;
    let bytes = spawn_blocking(move || three_mf::thumbnail(&p, number)).await??;
    Ok(([(header::CONTENT_TYPE, "image/png")], bytes).into_response())
}

async fn pick_layer(
    State(s): State<Shared>,
    Path((key, number, kind)): Path<(String, usize, String)>,
) -> Api<Response> {
    let mime = match kind.as_str() {
        "index" => "application/json",
        "top" | "pick" => "image/png",
        _ => return Err(ApiError(404, "未知的选件图层".into())),
    };
    let item = read(&s.db()?, "files", &key)?;
    if number == 0 || item["plates"][number - 1]["number"] != number {
        return Err(ApiError(404, "找不到该盘".into()));
    }
    let file = path(&s, &item)?;
    let bytes = spawn_blocking(move || three_mf::pick::layer(&file, number, &kind)).await??;
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}

fn artifact(db: &Connection, kind: &str, key: &str) -> Api<Value> {
    match kind {
        "files" => read(db, kind, key),
        "jobs" => {
            let job = read(db, kind, key)?;
            if job["sliced"] != true {
                return Err(ApiError(409, "尚未生成切片".into()));
            }
            read(
                db,
                "files",
                job["output_id"].as_str().context("缺少输出编号")?,
            )
        }
        _ => Err(ApiError(404, "不支持此下载类型".into())),
    }
}
fn filename(file: &Value, kind: &str) -> Result<String> {
    let name = file["name"].as_str().context("缺少文件名")?;
    if kind == "jobs" {
        return Ok(format!(
            "{}.gcode.3mf",
            name.strip_suffix(".3mf").context("无效的工程后缀")?
        ));
    }
    Ok(name.to_owned())
}
async fn download(
    State(s): State<Shared>,
    Path((kind, key)): Path<(String, String)>,
) -> Api<Response> {
    let item = artifact(&s.db()?, &kind, &key)?;
    let name = filename(&item, &kind)?;
    let file = tokio::fs::File::open(path(&s, &item)?).await?;
    attachment(file, &name).await
}

async fn kx_gcode(State(s): State<Shared>, Path(key): Path<String>) -> Api<Response> {
    let (file, name) = spawn_blocking(move || -> Api<_> {
        let job = read(&s.db()?, "jobs", &key)?;
        if job["kx"] != true || job["machine"] != three_mf::kx::MODEL || job["output_id"] != key {
            return Err(ApiError(
                409,
                "请选择由 PrintDock 生成的 Kobra X 切片".into(),
            ));
        }
        let (name, path) = job_preview(&s, &key)?;
        let mut out = tempfile::tempfile_in(root(&s))?;
        extract_plate(&path, &mut out)?;
        out.rewind()?;
        let stem = name.strip_suffix(".3mf").context("缺少切片工程后缀")?;
        Ok((
            out,
            format!("KX-{}.gcode", stem.chars().take(70).collect::<String>()),
        ))
    })
    .await??;
    attachment(tokio::fs::File::from_std(file), &name).await
}

// Read-only association. The KX does not provide a digest for the on-device file.
pub(crate) fn kx_archive(s: &Shared, device: &str, name: &str, size: u64) -> Api<Option<Value>> {
    let Some(key) = name
        .strip_prefix("PrintDock-")
        .and_then(|v| v.strip_suffix(".gcode"))
    else {
        return Ok(None);
    };
    let job = match read(&s.db()?, "jobs", key) {
        Err(ApiError(404, _)) => return Ok(None),
        result => result?,
    };
    if job["kx"] != true
        || job["machine"] != three_mf::kx::MODEL
        || job["printer_id"] != device
        || job["output_id"] != key
        || job["sliced"] != true
    {
        return Ok(None);
    }
    let (title, file) = job_preview(s, key)?;
    let mut archive = zip::ZipArchive::new(File::open(file)?)?;
    if archive.by_name("Metadata/plate_1.gcode")?.size() != size {
        return Ok(None);
    }
    Ok(Some(
        json!({"id":key,"machine":job["machine"],"name":title,"material":job["print_material"],"grams":job["grams"]}),
    ))
}

fn extract_plate(path: &FsPath, out: &mut File) -> Api<()> {
    let mut archive = zip::ZipArchive::new(File::open(path)?)?;
    let entry = archive
        .by_name("Metadata/plate_1.gcode")
        .context("任务缺少打印盘 G-code")?;
    let size = entry.size();
    if !entry.is_file()
        || entry.encrypted()
        || entry.is_symlink()
        || !(1..=512 * 1024 * 1024).contains(&size)
    {
        return Err(ApiError(409, "切片不可读取或超过 512 MiB".into()));
    }
    if io::copy(&mut entry.take(size + 1), out)? != size {
        return Err(ApiError(409, "切片大小不符".into()));
    }
    Ok(())
}

async fn attachment(file: tokio::fs::File, name: &str) -> Api<Response> {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        utf8_percent_encode(name, NON_ALPHANUMERIC)
    );
    let size = file.metadata().await?.len();
    Ok((
        [
            (header::CONTENT_DISPOSITION, disposition),
            (header::CONTENT_TYPE, "application/octet-stream".into()),
            (header::CONTENT_LENGTH, size.to_string()),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

#[derive(Deserialize)]
struct Preset {
    name: String,
    file_id: String,
    settings: Value,
}
fn changes(mut values: Value) -> Result<Value> {
    values
        .as_object_mut()
        .context("缺少参数")?
        .retain(|_, value| !value.is_null());
    three_mf::validate_settings(&values)?;
    Ok(values)
}
fn save_preset(s: Shared, key: Option<String>, body: Preset) -> Api<Json<Value>> {
    let db = s.db()?;
    let file = read(&db, "files", &body.file_id)?;
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 50 || file["editable"] != true {
        return Err(ApiError(
            422,
            "请选择可编辑的工程并填写 1 至 50 字的预设名".into(),
        ));
    }
    let values = changes(body.settings)?;
    let key = if let Some(key) = key {
        read(&db, "presets", &key)?;
        key
    } else {
        id()
    };
    let row = json!({"id":key,"name":name,"machine":file["machine"],"nozzle":file["nozzle"],"material":file["material"],
        "settings":values,"updated_at":now()});
    save(&db, "presets", &row)?;
    Ok(Json(row))
}
async fn create_preset(State(s): State<Shared>, Json(body): Json<Preset>) -> Api<Json<Value>> {
    save_preset(s, None, body)
}
async fn update_preset(
    State(s): State<Shared>,
    Path(key): Path<String>,
    Json(body): Json<Preset>,
) -> Api<Json<Value>> {
    save_preset(s, Some(key), body)
}

fn compatible(file: &Value, preset: &Value) -> Api<Value> {
    let values = changes(preset["settings"].clone())?;
    if file["machine"] != preset["machine"]
        || file["nozzle"] != preset["nozzle"]
        || (file["material"] != preset["material"]
            && [
                "nozzle_temperature",
                "filament_flow_ratio",
                "filament_max_volumetric_speed",
            ]
            .iter()
            .any(|k| !values[*k].is_null()))
    {
        return Err(ApiError(
            409,
            "预设的机型、喷嘴或第一槽耗材与工程不兼容".into(),
        ));
    }
    Ok(values)
}

#[derive(Deserialize)]
struct Build {
    plate: usize,
    object_id: Option<String>,
    copies: Option<usize>,
    selections: Option<Vec<Pick>>,
    preset_id: Option<String>,
    overrides: Option<Value>,
    bambu_target: Option<String>,
    slice: bool,
    #[serde(default)]
    u1: bool,
    #[serde(default)]
    kx: bool,
    tool_map: Option<Vec<usize>>,
    bed_type: Option<String>,
}
fn selection(file: &Value, body: &Build) -> Result<(Vec<Pick>, Vec<Value>)> {
    ensure!(
        file["editable"] == true && body.plate > 0,
        "工程不可编辑或盘号错误"
    );
    let plate = &file["plates"][body.plate - 1];
    let objects = plate["objects"].as_array().context("找不到该盘")?;
    ensure!(
        !objects.is_empty() && plate["number"] == body.plate,
        "找不到该盘的对象"
    );
    // Keep the original request format for whole plates and earlier single-item jobs.
    let picks = match (&body.selections, &body.object_id, body.copies) {
        (Some(picks), None, None) if !picks.is_empty() => picks.clone(),
        (None, Some(id), Some(copies)) => vec![Pick {
            id: id.clone(),
            copies,
        }],
        (None, None, Some(1)) => Vec::new(),
        _ => anyhow::bail!("请选择整盘或指定零件和数量，不能混用两种模式"),
    };
    three_mf::validate_picks(&picks)?;
    let mut items = Vec::new();
    for pick in &picks {
        let selected = objects
            .iter()
            .flat_map(|o| std::iter::once(o).chain(o["parts"].as_array().into_iter().flatten()))
            .find(|o| o["id"] == pick.id)
            .context("所选对象或部件不在该盘")?;
        let name = selected["name"].as_str().context("对象名称无效")?;
        items.push(json!({"id":pick.id,"name":name,"copies":pick.copies}));
    }
    Ok((picks, items))
}

async fn build(
    State(s): State<Shared>,
    Path(key): Path<String>,
    Json(body): Json<Build>,
) -> Api<Json<Value>> {
    spawn_blocking(move || generate(&s, &key, body)).await?
}
fn generate(s: &Shared, key: &str, body: Build) -> Api<Json<Value>> {
    let _guard = s
        .building
        .try_lock()
        .map_err(|_| ApiError(409, "切片器正在处理其他任务，请稍后重试".into()))?;
    let mut db = s.db()?;
    let file = read(&db, "files", key)?;
    let (picks, items) = selection(&file, &body)?;
    let total: usize = picks.iter().map(|p| p.copies).sum();
    let (preset_name, mut values) = if let Some(preset_id) = &body.preset_id {
        let preset = read(&db, "presets", preset_id)?;
        (preset["name"].clone(), compatible(&file, &preset)?)
    } else {
        (json!(""), json!({}))
    };
    if let Some(overrides) = &body.overrides {
        three_mf::validate_settings(overrides)?;
        values
            .as_object_mut()
            .context("参数格式错误")?
            .extend(overrides.as_object().context("缺少调整参数")?.clone());
    }
    let source = verify(s, &file)?;
    let work = tempfile::tempdir_in(root(s))?;
    let (info, stats) = if let Some(model) = &body.bambu_target {
        if body.u1
            || body.kx
            || !body.slice
            || body.tool_map.is_some()
            || body.bed_type.is_some()
            || body.preset_id.is_some()
        {
            return Err(ApiError(409, "切换拓竹机型时请使用目标机型工艺".into()));
        }
        let studio = devices::studio().context("未检测到 Bambu Studio 切片器")?;
        let converted = tempfile::tempdir_in(root(s))?;
        let project = three_mf::mesh::retarget(
            &source,
            converted.path(),
            &studio,
            body.plate,
            &picks,
            model,
        )?;
        let (info, mut stats) =
            three_mf::build(&project, work.path(), &studio, 1, &[], &values, true)?;
        if info["machine"] != *model || info["nozzle"] != "0.4" {
            return Err(ApiError(409, "切片机型或喷嘴不符".into()));
        }
        stats["bed_type"] = json!("Textured PEI Plate");
        (info, stats)
    } else if body.u1 || body.kx {
        if body.kx && (body.u1 || body.tool_map.is_some() || body.bed_type.is_some()) {
            return Err(ApiError(409, "KX 不适用 U1 的喷头映射或打印板设置".into()));
        }
        let (machine, target) = if body.kx {
            (three_mf::kx::MODEL, three_mf::u1::Target::Kx)
        } else {
            (
                U1,
                three_mf::u1::Target::U1 {
                    tool_map: body.tool_map.as_deref(),
                    bed_type: body.bed_type.as_deref(),
                },
            )
        };
        if !body.slice || (file["machine"] != machine && body.preset_id.is_some()) {
            return Err(ApiError(
                409,
                format!("请按 {machine} 参数重新切片，不能直接套用其他机型的预设"),
            ));
        }
        let orca = three_mf::u1::executable().context("未检测到 Snapmaker Orca 切片器")?;
        let result = three_mf::u1::build(
            &source,
            work.path(),
            &orca,
            body.plate,
            &picks,
            &values,
            target,
        )?;
        if result.0["machine"] != machine {
            return Err(ApiError(409, format!("输出工程未匹配 {machine}")));
        }
        result
    } else {
        if file["machine"] == three_mf::kx::MODEL {
            return Err(ApiError(409, "请选择纵维立方 KX 切片方式".into()));
        }
        if body.tool_map.is_some() || body.bed_type.is_some() || file["machine"] == "Snapmaker U1" {
            return Err(ApiError(409, "请选用 U1 切片方式".into()));
        }
        let studio = devices::studio().context("未检测到 Bambu Studio 切片器")?;
        three_mf::build(
            &source,
            work.path(),
            &studio,
            body.plate,
            &picks,
            &values,
            body.slice,
        )?
    };
    if body.bambu_target.is_none()
        && !body.u1
        && !body.kx
        && (info["machine"] != file["machine"] || info["nozzle"] != file["nozzle"])
    {
        return Err(ApiError(
            409,
            "切片器变更了机型或喷嘴，已停止生成，请核对工程".into(),
        ));
    }
    let stem = FsPath::new(file["name"].as_str().context("缺少工程名")?)
        .file_stem()
        .context("缺少工程名")?
        .to_string_lossy();
    let mut name = format!(
        "{} · 第{}盘",
        stem.chars().take(140).collect::<String>(),
        body.plate
    );
    if let [item] = items.as_slice() {
        let label: String = item["name"]
            .as_str()
            .context("缺少零件名称")?
            .chars()
            .filter(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c))
            .take(40)
            .collect();
        name.push_str(&format!(" · {label} × {total}"));
    } else if !picks.is_empty() {
        name.push_str(&format!(" · {} 项 {} 件", picks.len(), total));
    }
    let output = work.path().join("result.3mf");
    let item = entry(
        &output,
        &format!("{name}.3mf"),
        "generated",
        info,
        body.slice,
    )?;
    let single = if let [item] = items.as_slice() {
        Some(item)
    } else {
        None
    };
    let mut job = json!({
        "id":item["id"],"output_id":item["id"],"file_id":key,"name":file["name"],"created_at":item["created_at"],
        "plate":body.plate,"copies":if picks.is_empty(){1}else{total},
        "object_id":single.map(|t|&t["id"]),"object_name":single.map(|t|&t["name"]),
        "selections":items,
        "preset_id":body.preset_id,"preset_name":preset_name,"machine":item["machine"],"nozzle":item["nozzle"],
        "overrides":body.overrides,
        "settings":item["settings"],"status":if body.slice{"已切片"}else{"已生成"},"sliced":body.slice,"u1":body.u1,"kx":body.kx,
        "seconds":null,"grams":null,"printable":false,"warning":item["warning"],
        "printer_name":"","printer_id":null,"error":"","print_material":null
    });
    job.as_object_mut()
        .unwrap()
        .extend(stats.as_object().context("无效的切片结果")?.clone());
    if picks.iter().any(|p| p.id.contains(':')) {
        job["warning"] = json!(format!(
            "已单独取出部件，请复核方向与支撑。{}",
            job["warning"].as_str().context("缺少警告信息")?
        ));
    }
    let tx = db.transaction_with_behavior(Immediate)?;
    save(&tx, "files", &item)?;
    save(&tx, "jobs", &job)?;
    fs::rename(output, path(s, &item)?)?;
    tx.commit()?;
    Ok(Json(job))
}

const U1: &str = "Snapmaker U1";

pub(crate) fn pending(db: &Connection, device: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM library WHERE kind='jobs' AND json_extract(record,'$.printer_id')=?
        AND json_extract(record,'$.status') IN ('发送中','待设备确认','发送状态未知'))",
        [device], |r|r.get(0))?)
}

async fn targets(State(s): State<Shared>, Path(key): Path<String>) -> Api<Json<Value>> {
    spawn_blocking(move || {
        let db = s.db()?;
        let job = read(&db, "jobs", &key)?;
        if job["sliced"] != true || job["output_id"] != key || job["status"] != "已切片" {
            return Err(ApiError(409, "任务已提交或没有可发送的切片".into()));
        }
        if job["printable"] != true {
            return Ok(Json(
                json!({"tools":[],"printers":[],"warning":job["warning"]}),
            ));
        }
        let item = artifact(&db, "jobs", &key)?;
        let path = verify(&s, &item)?;
        let machine = item["machine"].as_str().context("缺少机型")?;
        let nozzle = item["nozzle"].as_str().context("缺少喷嘴")?;
        let u1 = machine == U1 && job["u1"] == true;
        let kx=machine==three_mf::kx::MODEL && job["kx"]==true;
        let adapter=if kx {"anycubic"} else if u1 {"moonraker"} else {"bambu"};
        let tools = if kx {
            three_mf::u1::kx_materials(&path,None)?
        } else if u1 {
            Vec::new()
        } else {
            three_mf::mapping(&path)?.0
        };
        let mut printers = Vec::new();
        let Json(dashboard) = devices::dashboard(&s, true)?;
        for p in dashboard["printers"].as_array().context("无法读取打印机")? {
            if p["availability"] == "offline"
                || p["model"] != machine
                || p["adapter"] != adapter
            {
                continue;
            }
            let id = p["id"].as_str().context("缺少打印机编号")?;
            let mut slots = Vec::new();
            let mut heads = Vec::new();
            let mut kx_slots = Vec::new();
            let blocked = p["availability"] != "ready";
            let reason = if kx && (!blocked || p["manual_check_id"].is_string()) {
                // Show the actual colors before the operator confirms the plate.
                match anycubic::ready(&s, id) {
                    Ok(available) => {
                        kx_slots = available;
                        if blocked {
                            p["availability_reason"].as_str().context("缺少盘面状态")?.to_owned()
                        } else {
                            String::new()
                        }
                    }
                    Err(e) => e.to_string(),
                }
            } else if blocked {
                p["availability_reason"].as_str().context("缺少设备检查结果")?.to_owned()
            } else if u1 {
                match cloud::u1_ready(&s, id, nozzle) {
                    Ok(reported) => {
                        heads = reported;
                        String::new()
                    }
                    Err(e) => e.to_string(),
                }
            } else {
                match ams::options(&s, id, machine, nozzle, &tools) {
                    Ok(available) => {
                        slots = available;
                        String::new()
                    }
                    Err(e) => e.to_string(),
                }
            };
            printers.push(
                json!({"id":id,"name":p["name"],"model":machine,"serial_masked":p["serial_masked"],
                "availability":p["availability"],"manual_check_id":p["manual_check_id"],"reason":reason,"slots":slots,"heads":heads,"kx_slots":kx_slots}),
            );
        }
        let tools = if u1 {
            job["tools"].clone()
        } else {
            json!(tools)
        };
        Ok(Json(json!({"tools":tools,"printers":printers})))
    })
    .await?
}

#[derive(Deserialize)]
struct Print {
    printer_id: String,
    confirm: bool,
    slots: Vec<ams::Selection>,
    #[serde(default)]
    kx_slots: Vec<anycubic::Selection>,
}
async fn print(
    State(s): State<Shared>,
    Path(key): Path<String>,
    Json(body): Json<Print>,
) -> Api<Json<Value>> {
    if !body.confirm {
        return Err(ApiError(422, "请先核对打印条件并确认".into()));
    }
    spawn_blocking(move || dispatch(&s, &key, &body.printer_id, body.slots, body.kx_slots)).await?
}
fn claim(
    s: &Shared,
    db: &mut Connection,
    key: &str,
    device: &str,
    slots: &[ams::Selection],
    kx_slots: &[anycubic::Selection],
) -> Api<()> {
    let tx = db.transaction_with_behavior(Immediate)?;
    let mut job = read(&tx, "jobs", key)?;
    if job["printable"] != true
        || job["status"] != "已切片"
        || job["sliced"] != true
        || job["output_id"] != key
    {
        return Err(ApiError(409, "此切片不支持直发或已经提交".into()));
    }
    if job["kx"] == true {
        if kx_slots.is_empty()
            || !slots.is_empty()
            || job["machine"] != three_mf::kx::MODEL
            || job["u1"] == true
        {
            return Err(ApiError(409, "KX 任务的耗材或机型不匹配".into()));
        }
        job["kx_slots"] = json!(kx_slots);
    } else if !kx_slots.is_empty() {
        return Err(ApiError(409, "仅 KX 任务可指定 KX 料槽".into()));
    }
    reserve(s, tx, job, device, slots)
}

pub(crate) fn claim_storage(
    s: &Shared,
    db: &mut Connection,
    job: Value,
    device: &str,
    slots: &[ams::Selection],
) -> Api<()> {
    let tx = db.transaction_with_behavior(Immediate)?;
    let key = job["id"].as_str().context("缺少机内任务编号")?;
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM library WHERE kind='jobs' AND id=?)",
        [key],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(ApiError(409, "此任务已提交，请勿重复发送".into()));
    }
    reserve(s, tx, job, device, slots)
}

fn reserve(
    s: &Shared,
    tx: rusqlite::Transaction<'_>,
    mut job: Value,
    device: &str,
    slots: &[ams::Selection],
) -> Api<()> {
    let availability = devices::Availability::read(s, &tx, device)?;
    if availability.code != "ready" {
        return Err(ApiError(409, availability.reason.into()));
    }
    let u1 = job["machine"] == U1 && job["u1"] == true;
    let kx = job["machine"] == three_mf::kx::MODEL && job["kx"] == true;
    let name:String=tx.query_row("SELECT name FROM printers WHERE id=?1 AND host<>'' AND mqtt_connected=1
        AND (state IN ('idle','finish') OR (?2 AND state='已取消')) AND ((?2 AND adapter='moonraker' AND model='Snapmaker U1')
        OR (?3 AND adapter='anycubic' AND model='Anycubic Kobra X' AND state='idle')
        OR (NOT ?2 AND NOT ?3 AND adapter='bambu' AND firmware_control=1))",
        params![device,u1,kx],|r|r.get(0)).optional()?.ok_or_else(||ApiError(409,"目标设备未空闲、未连接或不允许控制".into()))?;
    job["slots"] = json!(slots);
    job["printable"] = json!(false);
    job["status"] = json!("发送中");
    job["printer_id"] = json!(device);
    job["printer_name"] = json!(name);
    job["submitted_at"] = json!(now());
    if availability.bed["status"] == "manual" {
        job["manual_bed_at"] = availability.bed["confirmed_at"].clone();
    }
    save(&tx, "jobs", &job)?;
    // A confirmation may have been left open during another job or camera check.
    s.beds
        .take_clear(device, &availability.state)
        .map_err(|e| ApiError(409, e.to_string()))?;
    tx.commit()?;
    Ok(())
}
fn dispatch(
    s: &Shared,
    key: &str,
    device: &str,
    slots: Vec<ams::Selection>,
    kx_slots: Vec<anycubic::Selection>,
) -> Api<Json<Value>> {
    let mut db = s.db()?;
    let job = read(&db, "jobs", key)?;
    if job["printable"] != true || job["status"] != "已切片" || job["output_id"] != key {
        return Err(ApiError(409, "此任务不可发送或已经提交".into()));
    }
    let item = artifact(&db, "jobs", key)?;
    if item["sliced"] != true || item["source"] != "generated" {
        return Err(ApiError(409, "请先在本机重新切片".into()));
    }
    let file = verify(s, &item)?;
    let machine = item["machine"].as_str().context("缺少机型")?;
    let nozzle = item["nozzle"].as_str().context("缺少喷嘴")?;
    if job["machine"] != machine || job["nozzle"] != nozzle || item["id"] != key {
        return Err(ApiError(409, "切片与任务的机型、喷嘴或文件不一致".into()));
    }
    if machine != three_mf::kx::MODEL && !kx_slots.is_empty() {
        return Err(ApiError(409, "仅 KX 任务可指定 KX 料槽".into()));
    }
    let sent = if machine == three_mf::kx::MODEL {
        if job["kx"] != true
            || job["u1"] == true
            || nozzle != "0.4"
            || !slots.is_empty()
            || kx_slots.is_empty()
        {
            return Err(ApiError(409, "请选择本机 KX 切片及对应的供料位置".into()));
        }
        let a = devices::Availability::read(s, &db, device)?;
        if a.code != "ready" {
            return Err(ApiError(409, a.reason.into()));
        }
        let mut temp = tempfile::Builder::new()
            .suffix(".gcode")
            .tempfile_in(root(s))?;
        extract_plate(&file, temp.as_file_mut())?;
        let gcode = temp.into_temp_path();
        let tools = three_mf::u1::kx_materials(&file, Some(&gcode))?;
        let available = anycubic::ready(s, device)?;
        anycubic::validate(&tools, &kx_slots, &available)?;
        claim(s, &mut db, key, device, &slots, &kx_slots)?;
        anycubic::send(s, device, &gcode, key, &tools, &kx_slots)
    } else if machine == U1 {
        if job["u1"] != true || !slots.is_empty() {
            return Err(ApiError(409, "U1 只能使用按物理喷头切片的 U1 任务".into()));
        }
        let heads = cloud::u1_ready(s, device, nozzle)?;
        let tools = job["tools"].as_array().context("缺少 U1 喷头配置")?;
        if tools.is_empty()
            || !tools.iter().all(|tool| {
                heads.iter().any(|h| {
                    h["ready"] == true
                        && h["tool"] == tool["tool"]
                        && h["material"] == tool["material"]
                })
            })
        {
            return Err(ApiError(
                409,
                "U1 喷头或材料不匹配，请刷新后调整物理喷头".into(),
            ));
        }
        let mut temp = tempfile::Builder::new()
            .suffix(".gcode")
            .tempfile_in(root(s))?;
        extract_plate(&file, temp.as_file_mut())?;
        let gcode = temp.into_temp_path();
        claim(s, &mut db, key, device, &slots, &[])?;
        cloud::send_u1(s, device, &gcode, nozzle, key)
    } else {
        let (tools, count) = three_mf::mapping(&file)?;
        let plan = ams::Plan {
            tools,
            count,
            selected: slots,
        };
        plan.validate(s, device, machine, nozzle)?;
        claim(s, &mut db, key, device, &plan.selected, &[])?;
        printer::send(s, device, &file, machine, nozzle, &plan)
    };
    record_dispatch(&mut db, key, sent)
}

pub(crate) fn record_dispatch(
    db: &mut Connection,
    key: &str,
    sent: Result<String>,
) -> Api<Json<Value>> {
    // MQTT can report progress before the send call returns.
    let tx = db.transaction_with_behavior(Immediate)?;
    let mut job = read(&tx, "jobs", key)?;
    if job["status"] == "发送中" {
        match &sent {
            Ok(_) => job["status"] = json!("待设备确认"),
            Err(e) => {
                job["status"] = if e.is::<anycubic::StartUnknown>() {
                    json!("发送状态未知")
                } else {
                    json!("发送失败")
                };
                job["error"] = json!(e.to_string());
            }
        }
    }
    if let Ok(msg) = &sent {
        job["message"] = json!(msg)
    }
    save(&tx, "jobs", &job)?;
    tx.commit()?;
    Ok(Json(
        json!({"message":sent.map_err(|e|ApiError(409,e.to_string()))?}),
    ))
}

pub fn report_u1(
    s: &Shared,
    filename: &str,
    device: &str,
    status: &str,
    original: Option<&str>,
) -> Result<()> {
    // A reprint can keep the last completed filename while starting. Only
    // accept its terminal report after observing the new print in progress.
    let stored: Option<String> = s
        .db()?
        .query_row(
            "SELECT id FROM library WHERE kind='jobs' AND json_extract(record,'$.printer_id')=?1
         AND json_extract(record,'$.storage')=1 AND json_extract(record,'$.name')=?2
         AND json_extract(record,'$.status') IN ('发送中','待设备确认','打印中','准备中','已暂停')
         ORDER BY rowid DESC LIMIT 1",
            params![device, filename],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(key) = stored.as_deref().or(original) {
        report_print(s, key, device, status)?
    }
    Ok(())
}

pub fn report_print(s: &Shared, key: &str, device: &str, status: &str) -> Result<()> {
    let label = match status.to_ascii_lowercase().as_str() {
        "running" => "打印中",
        "prepare" => "准备中",
        "pause" | "paused" => "已暂停",
        "finish" => "打印完成",
        "failed" => "打印失败",
        "cancelled" | "canceled" => "已取消",
        _ => return Ok(()),
    };
    s.db()?.execute(
        "UPDATE library SET record=json_set(record,'$.status',?1,'$.reported_at',?2)
        WHERE kind='jobs' AND id=?3 AND json_extract(record,'$.printer_id')=?4
        AND (json_extract(record,'$.storage') IS NOT 1 OR json_extract(record,'$.u1') IS NOT 1
             OR ?1 IN ('打印中','已暂停') OR json_extract(record,'$.status') IN ('打印中','已暂停'))
        AND json_extract(record,'$.status') NOT IN ('打印完成','打印失败','已取消',?1)",
        params![label, now(), key, device],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_kx_plates_require_a_bound_output_and_no_previous_submission() {
        let j = json!({"id":"x","output_id":"x","machine":"Anycubic Kobra X","nozzle":"0.4","kx":true,"u1":false,
            "sliced":true,"printable":false,"printer_id":null,"status":"已切片",
            "warning":"请检查支撑。已用 Kobra X 0.4 mm 配置重新切片。请核对打印板、耗材及颜色，下载 G-code 后在机身打印。"});
        let decode = |job: &Value| decode_record("jobs", &job.to_string()).unwrap();
        let upgraded = decode(&j);
        assert_eq!(upgraded["printable"], true);
        assert!(
            upgraded["warning"]
                .as_str()
                .unwrap()
                .starts_with("请检查支撑。")
        );
        assert!(!upgraded["warning"].as_str().unwrap().contains("机身打印"));
        for (key, bad) in [
            ("kx", json!(false)),
            ("u1", json!(true)),
            ("printer_id", json!("p")),
            ("status", json!("待设备确认")),
            ("output_id", json!("other")),
            ("nozzle", json!("0.6")),
            ("warning", json!("不兼容")),
            ("machine", json!("Snapmaker U1")),
        ] {
            let mut item = j.clone();
            item[key] = bad;
            assert_eq!(decode(&item)["printable"], false);
        }
    }

    #[test]
    fn kx_local_preview_requires_same_printer_name_size_and_intact_archive() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let s = crate::AppState::init(temp.path().into(), true).unwrap();
        let key = id();
        let name = format!("PrintDock-{key}.gcode");
        let mut item = json!({"id":key,"name":"sample.3mf","sliced":true,"source":"generated"});
        fs::create_dir_all(root(&s)).unwrap();
        let file = path(&s, &item).unwrap();
        let mut archive = zip::ZipWriter::new(File::create(&file).unwrap());
        archive
            .start_file(
                "Metadata/plate_1.gcode",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        archive.write_all(b"test").unwrap();
        archive.finish().unwrap();
        item["sha256"] = json!(digest(&file).unwrap());
        let db = s.db().unwrap();
        save(&db, "files", &item).unwrap();
        save(
            &db,
            "jobs",
            &json!({"id":key,"output_id":key,"printer_id":"p","kx":true,
            "machine":three_mf::kx::MODEL,"sliced":true,"print_material":"PLA"}),
        )
        .unwrap();
        assert_eq!(
            kx_archive(&s, "p", &name, 4).unwrap().unwrap()["material"],
            "PLA"
        );
        assert!(kx_archive(&s, "p", &name, 3).unwrap().is_none());
        assert!(kx_archive(&s, "q", &name, 4).unwrap().is_none());
        assert!(
            kx_archive(&s, "p", "PrintDock-other.gcode", 4)
                .unwrap()
                .is_none()
        );
        fs::write(file, b"changed").unwrap();
        assert!(kx_archive(&s, "p", &name, 4).is_err());
    }

    #[test]
    fn kx_claim_needs_clear_plate_and_correct_device_and_can_only_be_used_once() {
        let temp = tempfile::tempdir().unwrap();
        let s = crate::AppState::init(temp.path().into(), true).unwrap();
        let mut db = s.db().unwrap();
        db.execute("INSERT INTO printers(id,name,serial,host,created_at,updated_at,adapter,model,state,firmware_control,mqtt_connected,online,last_seen)
           VALUES ('p','mock','mock','127.0.0.1','','','anycubic','Anycubic Kobra X','idle',0,1,1,?)",[now()]).unwrap();
        let job = json!({"id":"k","output_id":"k","machine":"Anycubic Kobra X","kx":true,"u1":false,
            "sliced":true,"printable":true,"status":"已切片"});
        save(&db, "jobs", &job).unwrap();
        let choices: Vec<anycubic::Selection> =
            serde_json::from_value(json!([{"id":1,"index":2,"color":"#ABCDEF"}])).unwrap();
        for status in ["uncertain", "present", "capturing", "unavailable"] {
            s.beds.mock_check("p", "idle", status);
            assert_eq!(
                claim(&s, &mut db, "k", "p", &[], &choices).unwrap_err().0,
                409
            );
        }
        s.beds.mock_check("p", "idle", "clear");
        assert!(claim(&s, &mut db, "k", "p", &[], &[]).is_err());
        db.execute(
            "UPDATE printers SET model='Snapmaker U1',adapter='moonraker',payload_json=?",
            [json!({"idle_safe":true}).to_string()],
        )
        .unwrap();
        assert!(claim(&s, &mut db, "k", "p", &[], &choices).is_err());
        db.execute(
            "UPDATE printers SET model='Anycubic Kobra X',adapter='anycubic'",
            [],
        )
        .unwrap();
        claim(&s, &mut db, "k", "p", &[], &choices).unwrap();
        let history = read(&db, "jobs", "k").unwrap();
        assert_eq!(history["kx_slots"][0]["index"], 2);
        assert_eq!(history["status"], "发送中");
        assert!(claim(&s, &mut db, "k", "p", &[], &choices).is_err());
        report_print(&s, "k", "p", "running").unwrap();
        let _ = record_dispatch(&mut db, "k", Ok("request sent".into())).unwrap();
        assert_eq!(read(&db, "jobs", "k").unwrap()["status"], "打印中");
    }

    #[test]
    fn presets_apply_process_only_across_materials() {
        let file = json!({"machine":"A1","nozzle":"0.4","material":"PLA"});
        let mut preset = json!({"machine":"A1","nozzle":"0.4","material":"PETG","settings":{"layer_height":0.2,"nozzle_temperature":null}});
        assert_eq!(
            compatible(&file, &preset).unwrap(),
            json!({"layer_height":0.2})
        );
        preset["settings"]["nozzle_temperature"] = json!(250);
        assert_eq!(compatible(&file, &preset).unwrap_err().0, 409);
        preset["material"] = json!("PLA");
        preset["nozzle"] = json!("0.6");
        assert_eq!(compatible(&file, &preset).unwrap_err().0, 409);
        assert!(changes(json!({"wall_loops":null})).is_err());
    }
    #[test]
    fn selected_part_must_belong_to_plate() {
        let file = json!({"editable":true,"plates":[{"number":1,"objects":[{"id":"1","parts":[{"id":"1:3","name":"轮"}]}]}]});
        let mut body = Build {
            plate: 1,
            object_id: Some("1:3".into()),
            copies: Some(3),
            selections: None,
            preset_id: None,
            overrides: None,
            bambu_target: None,
            slice: false,
            u1: false,
            kx: false,
            tool_map: None,
            bed_type: None,
        };
        assert_eq!(
            selection(&file, &body).unwrap().1,
            vec![json!({"id":"1:3","name":"轮","copies":3})]
        );
        body.plate = 2;
        assert!(selection(&file, &body).is_err());
        body.plate = 1;
        body.object_id = None;
        assert!(selection(&file, &body).is_err());
    }
    #[test]
    fn plate_manifest_resolves_names_and_rejects_wrong_or_ambiguous_selections() -> Result<()> {
        let file = json!({"editable":true,"plates":[{"number":1,"objects":[
            {"id":"8","name":"Washer","parts":[]},
            {"id":"10","name":"Washer","parts":[]},
            {"id":"12","name":"Stick","parts":[{"id":"12:13","name":"Grip"}]}
        ]},{"number":2,"objects":[{"id":"14","name":"Back"}]}]});
        let request = |items: Value| -> Result<Build> {
            Ok(serde_json::from_value(
                json!({"plate":1,"slice":true,"selections":items}),
            )?)
        };
        let mut body =
            request(json!([{"id":"10","name":"fake","copies":2},{"id":"12:13","copies":3}]))?;
        let (picks, manifest) = selection(&file, &body)?;
        assert_eq!(picks[0].id, "10");
        assert_eq!(
            manifest,
            vec![
                json!({"id":"10","name":"Washer","copies":2}),
                json!({"id":"12:13","name":"Grip","copies":3})
            ]
        );
        body.copies = Some(1);
        assert!(selection(&file, &body).is_err());
        for items in [
            json!([]),
            json!([{"id":"8","copies":0}]),
            json!([{"id":"14","copies":1}]),
            json!([{"id":"8","copies":38},{"id":"10","copies":13}]),
            json!([{"id":"8","copies":1},{"id":"8","copies":2}]),
            json!([{"id":"12:13","copies":2},{"id":"12","copies":1}]),
        ] {
            assert!(selection(&file, &request(items)?).is_err());
        }
        assert!(request(json!([{"id":"8","copies":1.5}])).is_err());
        Ok(())
    }

    #[test]
    fn legacy_multicolour_jobs_reopen_only_while_unsubmitted() -> Result<()> {
        let mut j = json!({"status":"已切片","printable":false,"nozzle":"0.4",
            "warning":"多耗材或多喷嘴任务请在 Studio 中确认映射后发送。"});
        let decode = |job: &Value| decode_record("jobs", &job.to_string()).unwrap();
        assert_eq!(decode(&j)["printable"], true);
        j["nozzle"] = json!("0.4 / 0.4");
        assert_eq!(decode(&j)["printable"], false);
        j["nozzle"] = json!("0.4");
        j["status"] = json!("待设备确认");
        assert_eq!(decode(&j)["printable"], false);
        j["status"] = json!("已切片");
        j["warning"] = json!("有越界对象");
        assert_eq!(decode(&j)["printable"], false);
        Ok(())
    }

    #[test]
    fn storage_reprint_ignores_previous_finish_and_wrong_filename() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::AppState::init(temp.path().into(), true).unwrap();
        let mut db = state.db().unwrap();
        db.execute("INSERT INTO printers(id,name,serial,host,created_at,updated_at,model,adapter,state,mqtt_connected)
            VALUES ('p','U1','mock','127.0.0.1','','','Snapmaker U1','moonraker','finish',1)",[]).unwrap();
        let job =
            json!({"id":"run","name":"a.gcode","machine":"Snapmaker U1","storage":true,"u1":true});
        db.execute(
            "UPDATE printers SET online=1,last_seen=?1,payload_json=?2",
            params![now(), json!({"idle_safe":true}).to_string()],
        )
        .unwrap();
        for status in ["present", "uncertain", "unavailable", "checking"] {
            state.beds.mock_check("p", "finish", status);
            assert_eq!(
                claim_storage(&state, &mut db, job.clone(), "p", &[])
                    .unwrap_err()
                    .0,
                409
            );
            assert!(!pending(&db, "p").unwrap());
        }
        state.beds.mock_check("p", "finish", "clear");
        claim_storage(&state, &mut db, job.clone(), "p", &[]).unwrap();
        assert!(state.beds.summary("p", "finish", true).is_null());
        for (name, phase, expected) in [
            ("a.gcode", "finish", "发送中"),
            ("b.gcode", "running", "发送中"),
            ("a.gcode", "running", "打印中"),
            ("a.gcode", "finish", "打印完成"),
        ] {
            report_u1(&state, name, "p", phase, None).unwrap();
            assert_eq!(read(&db, "jobs", "run").unwrap()["status"], expected);
        }
        assert!(claim_storage(&state, &mut db, job, "p", &[]).is_err());
    }

    #[test]
    fn u1_claim_requires_the_right_adapter_and_exclusive_pending_job() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::AppState::init(temp.path().into(), true).unwrap();
        let mut db = state.db().unwrap();
        db.execute("INSERT INTO printers(id,name,serial,host,created_at,updated_at,model,state,firmware_control,mqtt_connected)
            VALUES ('p','U1','mock','127.0.0.1','','','Snapmaker U1','finish',0,1)",[]).unwrap();
        for id in ["first", "second"] {
            save(
                &db,
                "jobs",
                &json!({"id":id,"output_id":id,"machine":"Snapmaker U1","u1":true,
                "status":"已切片","printable":true,"sliced":true}),
            )
            .unwrap();
        }
        db.execute(
            "UPDATE printers SET online=1,last_seen=?1,payload_json=?2",
            params![now(), json!({"idle_safe":true}).to_string()],
        )
        .unwrap();
        state.beds.mock_check("p", "finish", "clear");
        assert!(claim(&state, &mut db, "first", "p", &[], &[]).is_err());
        db.execute("UPDATE printers SET adapter='moonraker'", [])
            .unwrap();
        claim(&state, &mut db, "first", "p", &[], &[]).unwrap();
        state.beds.mock_check("p", "finish", "clear");
        assert_eq!(
            claim(&state, &mut db, "second", "p", &[], &[])
                .unwrap_err()
                .0,
            409
        );
        report_print(&state, "first", "p", "cancelled").unwrap();
        assert_eq!(read(&db, "jobs", "first").unwrap()["status"], "已取消");
        claim(&state, &mut db, "second", "p", &[], &[]).unwrap();
    }
    #[test]
    fn job_can_only_be_claimed_once_and_only_matching_reports_update_it() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::AppState::init(temp.path().into(), true).unwrap();
        let mut db = state.db().unwrap();
        db.execute("INSERT INTO printers(id,name,serial,host,created_at,updated_at,firmware_control,mqtt_connected)
            VALUES('p','Mock','mock','192.168.1.2','','',0,1)",[]).unwrap();
        save(
            &db,
            "jobs",
            &json!({"id":"job","output_id":"job","status":"已切片","printable":true,"sliced":true}),
        )
        .unwrap();
        assert!(claim(&state, &mut db, "job", "p", &[], &[]).is_err());
        db.execute("UPDATE printers SET serial='039test',online=1,firmware_control=1,state='finish',last_seen=?1,payload_json=?2",params![now(),json!({"nozzle_diameter":0.4}).to_string()])
            .unwrap();
        assert!(claim(&state, &mut db, "job", "p", &[], &[]).is_err());
        state.beds.mock_check("p", "finish", "clear");
        claim(&state, &mut db, "job", "p", &[], &[]).unwrap();
        assert_eq!(
            claim(&state, &mut db, "job", "p", &[], &[]).unwrap_err().0,
            409
        );
        report_print(&state, "job", "other", "running").unwrap();
        assert_eq!(read(&db, "jobs", "job").unwrap()["status"], "发送中");
        report_print(&state, "job", "p", "FINISH").unwrap();
        report_print(&state, "job", "p", "running").unwrap();
        assert_eq!(read(&db, "jobs", "job").unwrap()["status"], "打印完成");
    }
}
