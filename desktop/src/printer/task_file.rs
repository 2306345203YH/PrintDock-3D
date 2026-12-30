use super::{Link, Live, Shared, ftps, job_id, local_ip, machine_name, storage, text_value};
use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};

struct Task {
    name: String,
    plate: Option<u32>,
    layers: Option<u64>,
    infer_title: bool,
    stored_hash: Option<String>,
    key: String,
    paths: Vec<String>,
    no_media: bool,
}

fn plate_number(file: &str) -> Option<u32> {
    let stem = file.strip_suffix(".gcode").unwrap_or(file);
    let n = stem
        .strip_prefix("plate_")
        .or_else(|| stem.rsplit_once("_plate_").map(|x| x.1))?;
    n.parse::<u32>().ok().filter(|n| *n > 0)
}

fn safe_leaf(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !matches!(s, "." | "..")
        && s.trim() == s
        && !s.contains(['/', '\\', ':', '?', '#', '*', '[', ']'])
        && !s.chars().any(char::is_control)
}

// Only a path on printer storage is downloadable. /data/Metadata/plate_N.gcode
// identifies the active plate in RAM, never a generic file of that name on the card.
fn storage_path(value: &str) -> Option<String> {
    let path = if let Some(uri) = value
        .strip_prefix("ftp:///")
        .or_else(|| value.strip_prefix("file:///"))
    {
        percent_encoding::percent_decode_str(uri)
            .decode_utf8()
            .ok()?
            .into_owned()
    } else {
        value.to_owned()
    };
    let path = path.strip_prefix('/').unwrap_or(&path);
    let path = path.strip_prefix("sdcard/").unwrap_or(path);
    let file = match path.rsplit_once('/') {
        Some(("cache" | "model", file)) => file,
        None => path,
        _ => return None,
    };
    let lower = file.to_ascii_lowercase();
    (safe_leaf(file)
        && (lower.ends_with(".3mf") || lower.ends_with(".gcode"))
        && !(lower.starts_with("plate_") && plate_number(&lower).is_some()))
    .then(|| format!("/{path}"))
}

fn from_report(s: &Live, printer_id: &str) -> Result<Task> {
    ensure!(
        matches!(
            s.status().as_deref(),
            Some("running" | "prepare" | "pause" | "paused" | "finish" | "failed")
        ),
        "设备未报告当前打印任务"
    );
    let field = |k: &str| {
        s.report
            .get(k)
            .and_then(text_value)
            .filter(|v| !v.is_empty())
    };
    let subtask = field("subtask_name");
    let mut direct = None;
    let mut plate = field("plate_idx")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| *v > 0);
    for path in [field("gcode_file"), field("file")].into_iter().flatten() {
        if let Some(n) = path.rsplit('/').next().and_then(plate_number) {
            ensure!(
                plate.is_none_or(|p| p == n),
                "设备报告的盘号不一致，请等待状态刷新"
            );
            plate = Some(n);
        }
        if let Some(file) = storage_path(&path) {
            ensure!(
                direct.as_ref().is_none_or(|d| d == &file),
                "设备报告的任务路径不一致"
            );
            direct = Some(file);
        }
    }
    let name = subtask
        .filter(|s| safe_leaf(s))
        .or_else(|| direct.as_ref()?.rsplit('/').next().map(str::to_owned))
        .context("缺少有效的任务名称和文件路径")?;
    if let Some(n) = plate_number(&name) {
        ensure!(
            plate.is_none_or(|p| p == n),
            "任务名与当前盘号不一致，请等待状态刷新"
        );
        plate = Some(n);
    }
    let ids = [
        "task_id",
        "subtask_id",
        "lan_task_id",
        "project_id",
        "profile_id",
        "gcode_start_time",
    ]
    .map(|k| field(k).filter(|v| v != "0"));
    let identity = json!([printer_id, name, ids, direct, plate]);
    let key = format!("{:x}", Sha256::digest(identity.to_string()));
    let mut paths = Vec::new();
    let mut infer_title = false;
    if let Some(path) = direct {
        paths.push(path);
    } else if let Some(id) = name.strip_prefix("PrintDock-").and_then(job_id) {
        paths.push(format!("/{id}.gcode.3mf"));
    } else {
        infer_title = true;
        let lower = name.to_ascii_lowercase();
        let suffixes: &[&str] = if lower.ends_with(".3mf") || lower.ends_with(".gcode") {
            &[""]
        } else {
            &[".gcode.3mf", ".3mf"]
        };
        for dir in ["/cache/", "/", "/model/"] {
            for suffix in suffixes {
                paths.push(format!("{dir}{name}{suffix}"));
            }
        }
        // A project can be printed many times. Only current run identifiers
        // qualify as exact cache filenames, never a project or profile ID.
        for id in ids[..3]
            .iter()
            .flatten()
            .filter(|id| (6..=32).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()))
        {
            for ext in [".gcode.3mf", ".3mf"] {
                let path = format!("/cache/{id}{ext}");
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    let no_media = s.report.get("sdcard") == Some(&Value::Bool(false));
    let layers = field("total_layer_num")
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0);
    Ok(Task {
        name,
        plate,
        layers,
        infer_title,
        stored_hash: None,
        key,
        paths,
        no_media,
    })
}

fn current(state: &Shared, id: &str) -> Result<(Arc<Link>, Task)> {
    let link = state
        .links
        .0
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .context("设备尚未连接")?;
    ensure!(
        link.local && local_ip(&link.host),
        "需要已连接的拓竹局域网设备"
    );
    let s = link.live.lock().unwrap();
    ensure!(!s.stopped && s.client.is_some(), "设备连接已断开");
    let mut task = from_report(&s, id)?;
    ensure!(
        !task.name.contains(&link.password) && !task.name.contains(&link.serial),
        "任务名称含敏感信息"
    );
    drop(s);
    // A reprint retains its original storage path; the job UUID is not a
    // filename. Bind the review digest and plate to this exact printer.
    if let Some(job) = task.name.strip_prefix("PrintDock-").and_then(job_id)
        && let Some((path, plate, hash)) = state
            .db()?
            .query_row(
                "SELECT json_extract(record,'$.name'), json_extract(record,'$.plate'),
                json_extract(record,'$.sha256') FROM library WHERE kind='jobs' AND id=?
                AND json_extract(record,'$.printer_id')=? AND json_extract(record,'$.storage')=1",
                [job, id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
    {
        ensure!(
            storage::supported(&path) && plate > 0 && task.plate.is_none_or(|n| n == plate),
            "机内文件或盘号与打印记录不符"
        );
        task.paths = vec![format!("/{path}")];
        task.plate = Some(plate);
        task.stored_hash = Some(hash);
    }
    Ok((link, task))
}

pub fn task(state: &Shared, id: &str) -> Result<Value> {
    let (_, task) = current(state, id)?;
    Ok(json!({"name":task.name,"key":task.key,"plate":task.plate}))
}

fn check_plate(path: &Path, plate: Option<u32>) -> Result<Option<u32>> {
    if path.extension().is_some_and(|v| v == "3mf") {
        let archive =
            zip::ZipArchive::new(File::open(path)?).context("设备返回的切片不是有效的 3MF")?;
        let plates = archive.file_names().filter_map(|v| {
            let file = v.strip_prefix("Metadata/plate_")?.strip_suffix(".gcode")?;
            file.parse::<u32>().ok().filter(|n| *n > 0)
        });
        let mut matched = plates.filter(|&n| plate.is_none_or(|p| p == n));
        let selected = matched.next().context("设备切片中无法匹配当前盘号")?;
        ensure!(matched.next().is_none(), "设备切片中无法唯一匹配当前盘号");
        return Ok(Some(selected));
    }
    Ok(None)
}

fn title(task: &Task) -> &str {
    task.plate
        .and_then(|n| task.name.strip_suffix(&format!("_plate_{n}")))
        .unwrap_or(&task.name)
}

// Studio can use the internal project title as subtask_name while naming its
// cache file "Title (1)_Plate name.gcode.3mf". A suffix is only a candidate.
fn device_candidate<'a>(
    task: &Task,
    files: &'a [storage::Entry],
) -> Result<Option<(&'a storage::Entry, bool)>> {
    let mut found = None;
    for entry in files {
        let internal = entry.path.strip_prefix("emmc/history/");
        let exact = task
            .paths
            .iter()
            .filter_map(|p| p.strip_prefix('/'))
            .any(|p| p == entry.path || (task.stored_hash.is_none() && Some(p) == internal));
        let named = internal
            .and_then(|p| p.strip_suffix(".gcode.3mf"))
            .and_then(|stem| stem.strip_prefix(title(task)))
            .is_some_and(|tail| {
                let suffix = if let Some(copy) = tail.strip_prefix(" (") {
                    let Some((n, suffix)) = copy.split_once(')') else {
                        return false;
                    };
                    if !n.parse::<u32>().is_ok_and(|v| v > 0 && v.to_string() == n) {
                        return false;
                    }
                    suffix
                } else {
                    tail
                };
                suffix.is_empty() || suffix.strip_prefix('_').is_some_and(|s| !s.is_empty())
            });
        if exact || (named && task.infer_title) {
            ensure!(
                found.is_none(),
                "设备有多份同名切片，请在机内文件中确认本次任务"
            );
            found = Some((entry, !exact));
        }
    }
    Ok(found)
}

pub fn print_file(state: &Shared, id: &str, work: &Path) -> Result<PathBuf> {
    let (link, task) = current(state, id)?;
    let files = if storage::has_internal(&link) {
        storage::list(state, id)?
    } else {
        Vec::new()
    };
    let (path, verify_title) = if let Some((entry, verify)) = device_candidate(&task, &files)? {
        (storage::download(state, id, entry, work)?, verify)
    } else {
        ensure!(
            !task.paths.iter().any(|p| p.starts_with("/emmc/")),
            "原机内切片已不在设备中"
        );
        (
            ftps::download(&link, &task.paths, work, task.no_media)?,
            false,
        )
    };
    if let Some(expected) = &task.stored_hash {
        ensure!(
            &crate::library::digest(&path)? == expected,
            "机内切片与打印时的内容不同"
        );
    }
    let plate = check_plate(&path, task.plate)?;
    if verify_title {
        let model = machine_name(&link.serial, "").context("未知的打印机型号")?;
        let layers = task.layers.context("尚未上报当前任务的打印层数")?;
        ensure!(
            crate::toolpath::matches_device_project(
                &path,
                title(&task),
                &model,
                layers,
                plate.context("机内切片缺少盘号")? as usize
            )?,
            "机内切片标题、机型或总层数与任务不一致"
        );
    }
    let (after, fresh) = current(state, id)?;
    ensure!(
        Arc::ptr_eq(&after, &link) && fresh.key == task.key,
        "设备的打印任务已更换，请重试"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(data: Value) -> Result<Task> {
        let mut s = Live {
            blocked: true,
            ..Live::default()
        };
        s.merge(data.as_object().unwrap(), false);
        from_report(&s, "printer-test")
    }

    #[test]
    fn internal_reprints_require_one_candidate_and_verify_studio_titles() -> Result<()> {
        let mut task = sample(
            json!({"gcode_state":"RUNNING","subtask_name":"Case_plate_3",
            "file":"/data/Metadata/plate_3.gcode","total_layer_num":167}),
        )?;
        assert_eq!(title(&task), "Case");
        assert_eq!(task.layers, Some(167));
        let file = |name: &str| storage::Entry {
            path: name.into(),
            size: 100,
            modified: None,
        };
        let files = [
            file("emmc/history/Case (1)_test.gcode.3mf"),
            file("emmc/history/Case_plate_3.gcode.3mf"),
            file("emmc/history/Case (x)_test.gcode.3mf"),
            file("emmc/history/Case2.gcode.3mf"),
            file("emmc/bbl/Case.gcode.3mf"),
        ];
        assert_eq!(
            device_candidate(&task, &files[..1])?,
            Some((&files[0], true))
        );
        assert_eq!(
            device_candidate(&task, &files[1..])?,
            Some((&files[1], false))
        );
        assert_eq!(device_candidate(&task, &files[2..])?, None);
        assert!(device_candidate(&task, &files).is_err());
        task.stored_hash = Some("hash".into());
        task.infer_title = false;
        task.paths = vec!["/emmc/history/Case (1)_test.gcode.3mf".into()];
        assert_eq!(device_candidate(&task, &files)?, Some((&files[0], false)));
        Ok(())
    }

    #[test]
    fn task_key_tracks_run_and_plate_but_not_progress() -> Result<()> {
        let mut report = json!({"gcode_state":"RUNNING","subtask_name":"Case v2",
            "file":"/data/Metadata/plate_2.gcode","task_id":"12345678","project_id":"54321098",
            "subtask_id":"22222222","mc_percent":17,"sdcard":false});
        let task = sample(report.clone())?;
        assert!(task.no_media);
        assert_eq!(task.name, "Case v2");
        assert_eq!(task.key.len(), 64);
        assert_eq!(task.plate, Some(2));
        assert!(task.paths.contains(&"/cache/Case v2.gcode.3mf".to_owned()));
        assert!(task.paths.contains(&"/cache/22222222.3mf".to_owned()));
        assert!(
            !task
                .paths
                .iter()
                .any(|p| p.contains("plate_2") || p.contains("54321098"))
        );
        report["mc_percent"] = json!(54);
        report["gcode_state"] = json!("PAUSE");
        assert_eq!(task.key, sample(report.clone())?.key);
        report["subtask_id"] = json!("33333333");
        assert_ne!(task.key, sample(report.clone())?.key);
        report["subtask_name"] = json!("Case_plate_3");
        assert!(sample(report).is_err());
        Ok(())
    }

    #[test]
    fn exact_storage_paths_never_escape_into_non_print_files() -> Result<()> {
        let t = sample(
            json!({"gcode_state":"RUNNING","gcode_file":"file:///sdcard/cache/part%202.gcode.3mf"}),
        )?;
        assert_eq!(t.paths, ["/cache/part 2.gcode.3mf"]);
        assert_eq!(t.name, "part 2.gcode.3mf");
        assert_eq!(t.plate, None);
        assert_eq!(
            storage_path("ftp:///task.gcode").as_deref(),
            Some("/task.gcode")
        );
        for invalid in [
            "ftp://host/file.gcode",
            "../file.gcode",
            "/data/Metadata/plate_3.gcode",
            "ftp:///cache/%2e%2e%2ffile.gcode",
            "file:///sdcard/evil%0d%0aNOOP.3mf",
            "/cache/bad.ini",
        ] {
            assert!(storage_path(invalid).is_none());
        }
        assert!(sample(json!({"gcode_state":"RUNNING","subtask_name":"../escape"})).is_err());
        assert!(sample(json!({"gcode_state":"IDLE","subtask_name":"old print"})).is_err());
        Ok(())
    }

    #[test]
    fn reject_a_previous_plate_and_ambiguous_multi_plate_archives() -> Result<()> {
        let work = tempfile::tempdir()?;
        let path = work.path().join("sample.gcode.3mf");
        let mut zip = zip::ZipWriter::new(File::create_new(&path)?);
        for n in [1, 3] {
            zip.start_file(
                format!("Metadata/plate_{n}.gcode"),
                zip::write::SimpleFileOptions::default(),
            )?;
        }
        zip.finish()?;
        assert!(check_plate(&path, Some(1)).is_ok());
        assert!(check_plate(&path, Some(2)).is_err());
        assert!(check_plate(&path, None).is_err());
        Ok(())
    }
}
