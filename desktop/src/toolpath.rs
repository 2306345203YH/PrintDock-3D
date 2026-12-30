mod gcode;
mod studio;
pub(crate) use studio::matches_device_project;

use crate::{Api, ApiError, Shared, cloud, library, printer};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use flate2::{Compression, write::GzEncoder};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::task::spawn_blocking;

const CACHE_BYTES: usize = 96 * 1024 * 1024;
pub(crate) type Cache = Mutex<VecDeque<(String, Arc<Preview>)>>;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/library/jobs/{id}/toolpath", get(job_path))
        .route("/api/printers/{id}/toolpath", get(automatic).post(upload))
        .route("/api/printers/{id}/toolpath/status", get(status))
        .route("/api/printers/{id}/toolpath/library/{file}", post(saved))
}

// A generated job always contains a single output plate, regardless of the
// plate the selected parts came from. No live printer is involved in review.
async fn job_path(
    State(s): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<Response> {
    spawn_blocking(move || {
        let (name, file) = library::job_preview(&s, &id)?;
        Preview::open(&file, Some(1), "job", name)?.response(json!({"review":true}), headers)
    })
    .await?
}

struct Device {
    id: String,
    bambu: bool,
    kx: bool,
    model: String,
    live: Value,
}
impl Device {
    fn read(s: &Shared, id: String, required: bool) -> Api<Self> {
        let mut device=s.db()?.query_row(
            "SELECT adapter,model,serial,mqtt_connected,state,progress,current_layer,total_layers,
              CASE WHEN adapter='anycubic' AND state IN ('running','paused') THEN
                (SELECT j.id FROM library j WHERE j.kind='jobs' AND j.id=json_extract(printers.payload_json,'$.kx_job')
                 AND json_extract(j.record,'$.printer_id')=printers.id AND json_extract(j.record,'$.kx')=1
                 AND json_extract(j.record,'$.output_id')=j.id AND json_extract(j.record,'$.sliced')=1
                 AND json_extract(j.record,'$.status') IN ('打印中','已暂停')) END
              FROM printers WHERE id=?",
            [&id],|r|{
                let bambu=r.get::<_,String>(0)?=="bambu";
                let mut model=r.get::<_,String>(1)?;
                if bambu && let Some(label)=printer::machine_name(&r.get::<_,String>(2)?,&model){model=label}
                let kx=r.get::<_,String>(0)?=="anycubic";
                let mut live=json!({"online":r.get::<_,bool>(3)?,"state":r.get::<_,String>(4)?,"progress":r.get::<_,f64>(5)?,
                    "current_layer":r.get::<_,i64>(6)?,"total_layers":r.get::<_,i64>(7)?,"key":null,"name":null,"plate":null});
                if let Some(job)=r.get::<_,Option<String>>(8)? && live["online"]==true {
                    live["key"]=json!(format!("kx-{job}"));
                    live["name"]=json!(format!("PrintDock-{job}.gcode"));
                    live["plate"]=json!(1);
                }
                Ok(Self{id:id.clone(),bambu,kx,model,live})
            }).optional()?.ok_or_else(||ApiError(404,"打印机未登记".into()))?;
        if device.live["online"] != true {
            if required {
                return Err(ApiError(409, "打印机离线，可手动选择切片浏览".into()));
            }
            return Ok(device);
        }
        if device.kx {
            if required && device.live["key"].is_null() {
                return Err(ApiError(
                    409,
                    "KX 没有匹配的本机打印任务，可手动关联切片。".into(),
                ));
            }
            return Ok(device);
        }
        let task = if device.bambu {
            printer::task(s, &id)
        } else {
            cloud::task(s, &id)
        };
        match task {
            Ok(task) => {
                for k in ["key", "name", "plate"] {
                    device.live[k] = task[k].clone();
                }
            }
            Err(error) if required => return Err(error.into()),
            Err(error) => device.live["unavailable"] = json!(error.to_string()),
        }
        Ok(device)
    }
    fn plate(&self) -> Option<usize> {
        self.live["plate"].as_u64().map(|v| v as usize)
    }
    fn candidate(&self, s: &Shared, work: &std::path::Path) -> Api<(PathBuf, &'static str)> {
        if self.kx {
            let id = self.live["key"]
                .as_str()
                .and_then(|v| v.strip_prefix("kx-"))
                .context("KX 缺少任务标识")?;
            return Ok((library::job_preview(s, id)?.1, "kx"));
        }
        if !self.bambu {
            return Ok((cloud::print_file(s, &self.id, work)?, "device"));
        }
        let name = self.live["name"].as_str().context("未上报任务名")?;
        // A task submitted by PrintDock has an exact immutable job-to-file mapping.
        if let Some(key)=name.strip_prefix("PrintDock-")
            && uuid::Uuid::parse_str(key).is_ok()
            && s.db()?.query_row("SELECT EXISTS(SELECT 1 FROM library WHERE kind='jobs' AND id=?1
                 AND json_extract(record,'$.printer_id')=?2 AND json_extract(record,'$.output_id')=?1)",
                [key,&self.id],|r|r.get::<_,bool>(0))?{
            return Ok((library::preview_source(s,key)?.1,"job"));
        }
        match printer::print_file(s, &self.id, work) {
            Ok(path) => Ok((path, "device")),
            Err(err) => {
                if !s.isolated
                    && let Some(path) = studio::copy_candidate(
                        name,
                        &self.model,
                        self.live["total_layers"].as_u64().context("缺少打印层数")?,
                        self.plate(),
                        work,
                    )?
                {
                    return Ok((path, "studio"));
                }
                Err(ApiError(
                    409,
                    format!(
                        "{}。未匹配到唯一的本机切片，请选择这次打印的 G-code 或已切片 3MF",
                        err
                    ),
                ))
            }
        }
    }
}

pub(crate) struct Preview {
    paths: gcode::Paths,
    source: &'static str,
    name: String,
}
impl Preview {
    pub(crate) fn open(
        path: &std::path::Path,
        plate: Option<usize>,
        source: &'static str,
        name: String,
    ) -> Result<Self> {
        let mut paths = gcode::load(path, plate)?;
        // Consecutive extrusion segments often share an endpoint. Compress
        // the preview as per-axis micrometre deltas without touching G-code.
        let mut xyz = [0i32; 3];
        for (i, bytes) in paths.points.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let mm = f32::from_le_bytes(*bytes);
            let um = (mm * 1000.).round() as i32;
            bytes.copy_from_slice(&(um - xyz[i % 3]).to_le_bytes());
            xyz[i % 3] = um;
        }
        Ok(Self {
            paths,
            source,
            name,
        })
    }
    pub(crate) fn response(&self, mut live: Value, headers: HeaderMap) -> Api<Response> {
        live["name"] = json!(self.name);
        live["source"] = json!(self.source);
        live["encoding"] = json!("delta-um");
        live["layers"] = json!(self.paths.layers);
        let mut meta = serde_json::to_vec(&live)?;
        meta.resize(meta.len().next_multiple_of(4), b' ');
        let mut prefix = (meta.len() as u32).to_le_bytes().to_vec();
        prefix.extend(meta);
        let gzip = headers
            .get(header::ACCEPT_ENCODING)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.split(',').any(|v| v.trim() == "gzip"));
        let mut reply = if gzip {
            let mut out = GzEncoder::new(Vec::new(), Compression::default());
            out.write_all(&prefix)?;
            out.write_all(&self.paths.points)?;
            ([(header::CONTENT_ENCODING, "gzip")], out.finish()?).into_response()
        } else {
            prefix.extend(&self.paths.points);
            prefix.into_response()
        };
        reply
            .headers_mut()
            .insert(header::CONTENT_TYPE, "application/octet-stream".parse()?);
        reply
            .headers_mut()
            .insert(header::VARY, "Accept-Encoding".parse()?);
        Ok(reply)
    }
}

async fn status(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Value>> {
    let device = spawn_blocking(move || Device::read(&s, id, false)).await??;
    Ok(Json(device.live))
}

async fn automatic(
    State(s): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<Response> {
    spawn_blocking(move || {
        let device = Device::read(&s, id.clone(), true)?;
        let key = device.live["key"].as_str().context("未取得设备任务标识")?;
        let name = device.live["name"]
            .as_str()
            .context("未取得设备任务名")?
            .to_string();
        let mut cache = s.previews.lock().unwrap();
        if let Some((_, preview)) = cache.iter().find(|(k, _)| k == key) {
            if device.kx && device.live["total_layers"] != preview.paths.layers.len() {
                return Err(ApiError(
                    409,
                    "KX 回报的层数与本机切片不同，已停止跟随。".into(),
                ));
            }
            let preview = Arc::clone(preview);
            drop(cache);
            return preview.response(device.live, headers);
        }
        drop(cache);
        let work = tempfile::tempdir_in(s.home.join(".local"))?;
        let (path, source) = device.candidate(&s, work.path())?;
        let preview = Arc::new(Preview::open(&path, device.plate(), source, name)?);
        let latest = Device::read(&s, id, true)?;
        if latest.live["key"] != key {
            return Err(ApiError(409, "设备已切换任务，请重新读取".into()));
        }
        if matches!(source, "studio" | "kx")
            && latest.live["total_layers"] != preview.paths.layers.len()
        {
            return Err(ApiError(
                409,
                "本机切片与当前任务层数不同，请手动选择".into(),
            ));
        }
        cache = s.previews.lock().unwrap();
        cache.retain(|(k, _)| k != key);
        cache.push_back((key.to_owned(), Arc::clone(&preview)));
        while cache.len() > 16
            || cache
                .iter()
                .map(|(_, p)| p.paths.points.len())
                .sum::<usize>()
                > CACHE_BYTES
        {
            cache.pop_front();
        }
        drop(cache);
        preview.response(latest.live, headers)
    })
    .await?
}

#[test]
fn preview_coordinates_are_signed_micrometre_deltas() -> Result<()> {
    let mut source = tempfile::NamedTempFile::new()?;
    source.write_all(b"G0 X5.25 Y1 Z0.2\nG1 X2 E1\nG1 Y4 E2\n")?;
    let preview = Preview::open(source.path(), None, "upload", "test.gcode".to_string())?;
    let words = preview.paths.points.as_chunks::<4>().0;
    let values: Vec<_> = words.iter().map(|v| i32::from_le_bytes(*v)).collect();
    assert_eq!(values, [5250, 1000, 200, -3250, 0, 0, 0, 0, 0, 0, 3000, 0]);
    Ok(())
}

#[derive(Deserialize)]
struct Selection {
    plate: Option<usize>,
}
async fn saved(
    State(s): State<Shared>,
    Path((id, file)): Path<(String, String)>,
    Query(q): Query<Selection>,
    headers: HeaderMap,
) -> Api<Response> {
    spawn_blocking(move || {
        let device = Device::read(&s, id, false)?;
        let (name, path) = library::preview_source(&s, &file)?;
        Preview::open(&path, q.plate, "library", name)?.response(device.live, headers)
    })
    .await?
}

async fn upload(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<Selection>,
    headers: HeaderMap,
    mut form: Multipart,
) -> Api<Response> {
    use tokio::io::AsyncWriteExt;
    let mut field = form.next_field().await?.context("请选择切片文件")?;
    let name = field.file_name().context("缺少文件名")?.to_owned();
    let lower = name.to_ascii_lowercase();
    if field.name() != Some("file")
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || !(lower.ends_with(".gcode") || lower.ends_with(".3mf"))
    {
        return Err(ApiError(400, "请选择 .gcode 或已切片 .3mf 文件".into()));
    }
    let tmp = tempfile::NamedTempFile::new_in(s.home.join(".local"))?;
    let mut dest = tokio::fs::File::from_std(tmp.as_file().try_clone()?);
    let mut size = 0;
    while let Some(chunk) = field.chunk().await? {
        size += chunk.len();
        if size > 256 * 1024 * 1024 {
            return Err(ApiError(413, "最大上传 256 MB".into()));
        }
        dest.write_all(&chunk).await?;
    }
    dest.flush().await?;
    drop(dest);
    spawn_blocking(move || {
        let device = Device::read(&s, id, false)?;
        Preview::open(tmp.path(), q.plate, "upload", name)?.response(device.live, headers)
    })
    .await?
}
