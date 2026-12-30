mod vision;

use crate::{Api, ApiError, Shared, cloud, library, now, printer};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Monitor {
    latest: Mutex<HashMap<String, Check>>,
    model: vision::Model,
}
struct Check {
    request: Uuid,
    frame: Uuid,
    lighting: Option<&'static str>,
    device: Device,
    since: Instant,
    status: &'static str,
    message: String,
    captured: Option<String>,
    confirmed: Option<String>,
    jpeg: Option<Vec<u8>>,
}
impl Check {
    fn valid(&self, state: &str, online: bool) -> bool {
        online && self.device.state == state && self.since.elapsed() < TTL
    }
    fn active(&self) -> bool {
        matches!(self.status, "capturing" | "checking")
    }
    fn due(&self) -> bool {
        self.since.elapsed()
            >= match self.status {
                "present" => Duration::from_secs(60),
                "uncertain" | "unavailable" => Duration::from_secs(120),
                _ => TTL,
            }
    }
    fn json(&self) -> Value {
        json!({"status":self.status,"message":self.message,"captured_at":self.captured,"confirmed_at":self.confirmed,
            "check_id":self.request.to_string(),"lighting":self.lighting,
            "frame_id":self.jpeg.as_ref().map(|_|self.frame.to_string())})
    }
}
impl Monitor {
    pub fn invalidate(&self, id: &str) {
        self.latest.lock().unwrap().remove(id);
    }

    pub fn observe(&self, id: &str, state: &str, online: bool) {
        let mut records = self.latest.lock().unwrap();
        if records.get(id).is_some_and(|c| !c.valid(state, online)) {
            records.remove(id);
        }
    }

    pub fn take_clear(&self, id: &str, state: &str) -> Result<()> {
        let mut records = self.latest.lock().unwrap();
        let c = records.get(id).context("请先检查盘面，确认已清空")?;
        ensure!(
            c.valid(state, true),
            "设备状态已变更或画面过期，请重新检查盘面"
        );
        ensure!(
            (c.status == "clear" && c.jpeg.is_some() && c.captured.is_some())
                || (c.status == "manual" && c.confirmed.is_some()),
            "尚未确认盘面已清空，请先检查盘面"
        );
        records.remove(id);
        Ok(())
    }

    #[cfg(test)]
    pub fn mock_check(&self, id: &str, state: &str, status: &'static str) {
        self.latest.lock().unwrap().insert(
            id.into(),
            Check {
                request: Uuid::new_v4(),
                frame: Uuid::new_v4(),
                lighting: None,
                device: Device {
                    state: state.into(),
                    online: true,
                    adapter: "bambu".into(),
                    host: "127.0.0.1".into(),
                    pending: false,
                    low_bed: false,
                },
                since: Instant::now(),
                status,
                message: String::new(),
                captured: Some(now()),
                confirmed: None,
                jpeg: Some(vec![1, 2, 3]),
            },
        );
    }

    pub fn summary(&self, id: &str, state: &str, online: bool) -> Value {
        let records = self.latest.lock().unwrap();
        match records.get(id) {
            Some(c) if c.valid(state, online) => c.json(),
            _ => Value::Null,
        }
    }

    fn update(&self, id: &str, key: Uuid, f: impl FnOnce(&mut Check)) -> bool {
        let mut records = self.latest.lock().unwrap();
        if let Some(c) = records.get_mut(id)
            && c.request == key
            && c.since.elapsed() < TTL
        {
            f(c);
            return true;
        }
        false
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/printers/{id}/camera", get(status).post(capture))
        .route("/api/printers/{id}/camera/confirm", post(confirm_bed))
        .route("/api/printers/{id}/camera/{frame}", get(photo))
}

#[derive(Clone, PartialEq)]
struct Device {
    state: String,
    online: bool,
    adapter: String,
    host: String,
    pending: bool,
    low_bed: bool,
}

const DEVICES: &str = "SELECT state,online=1 AND mqtt_connected=1,adapter,host,id,
    CASE WHEN adapter='moonraker' THEN json_extract(payload_json,'$.low_bed') IS 1 ELSE 0 END FROM printers
    WHERE (adapter IN ('bambu','anycubic') OR (adapter='moonraker' AND model='Snapmaker U1'))";

impl Device {
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            state: r.get(0)?,
            online: r.get(1)?,
            adapter: r.get(2)?,
            host: r.get(3)?,
            pending: false,
            low_bed: r.get(5)?,
        })
    }
    fn read(s: &Shared, id: &str) -> Api<Self> {
        Self::load(&s.db()?, id)
    }
    fn load(db: &rusqlite::Connection, id: &str) -> Api<Self> {
        let mut device = db
            .query_row(&format!("{DEVICES} AND id=?"), [id], Self::row)
            .optional()?
            .ok_or_else(|| ApiError(404, "未找到支持摄像头的打印机".into()))?;
        device.pending = library::pending(db, id)?;
        Ok(device)
    }

    fn eligible(&self) -> bool {
        self.online && !self.host.trim().is_empty() && !self.pending && at_rest(&self.state)
    }
}
fn printing(state: &str) -> bool {
    matches!(state, "running" | "prepare" | "pause" | "paused")
}
fn at_rest(state: &str) -> bool {
    matches!(state, "finish" | "failed" | "idle" | "已取消")
}
async fn status(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Value>> {
    let device = Device::read(&s, &id)?;
    let record = s.beds.summary(&id, &device.state, device.online);
    if record.is_null() {
        return Ok(Json(
            json!({"status":"expired","captured_at":null,"frame_id":null,"message":"打印状态已改变或画面过期，请重新检查。"}),
        ));
    }
    Ok(Json(record))
}
async fn photo(
    State(s): State<Shared>,
    Path((id, frame)): Path<(String, String)>,
) -> Api<Response> {
    let frame =
        Uuid::parse_str(&frame).map_err(|_| ApiError(410, "画面已过期，请刷新。".into()))?;
    let d = Device::read(&s, &id)?;
    let records = s.beds.latest.lock().unwrap();
    let bytes = records
        .get(&id)
        .filter(|c| c.device == d && c.valid(&d.state, d.online) && c.frame == frame)
        .and_then(|c| c.jpeg.as_ref())
        .ok_or_else(|| ApiError(410, "画面已过期，请刷新。".into()))?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg")], bytes.clone()).into_response())
}

async fn capture(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Value>> {
    let (value, _) = begin(&s, id, false)?;
    Ok(Json(value))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManualCheck {
    check_id: String,
    confirm: bool,
}

async fn confirm_bed(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<ManualCheck>,
) -> Api<Json<Value>> {
    if !body.confirm {
        return Err(ApiError(422, "请先在机旁核实盘面已清空".into()));
    }
    tokio::task::spawn_blocking(move || confirm_for_device(&s, &id, &body.check_id)).await?
}

fn confirm_for_device(s: &Shared, id: &str, check_id: &str) -> Api<Json<Value>> {
    let mut db = s.db()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let device = Device::load(&tx, id)?;
    let availability = crate::devices::Availability::read(s, &tx, id)?;
    if availability.manual_check_id.as_deref() != Some(check_id) {
        return Err(ApiError(
            409,
            "当前检查不支持手动确认或已更新，请刷新设备".into(),
        ));
    }
    let mut records = s.beds.latest.lock().unwrap();
    let check = records
        .get_mut(id)
        .filter(|c| {
            c.device == device
                && c.valid(&device.state, device.online)
                && c.request.to_string() == check_id
                && matches!(c.status, "uncertain" | "unavailable")
        })
        .ok_or_else(|| ApiError(409, "设备或盘面检查已变化，请重新核实".into()))?;
    check.status = "manual";
    check.since = Instant::now();
    check.confirmed = Some(now());
    check.message = "已在机旁人工确认清盘，5 分钟内仅限一次提交。".into();
    check.jpeg = None;
    check.captured = None;
    check.lighting = None;
    Ok(Json(json!({"message":"已手动确认清盘，尚未发送打印任务"})))
}

fn begin(s: &Shared, id: String, automatic: bool) -> Api<(Value, Option<thread::JoinHandle<()>>)> {
    let d = Device::read(s, &id)?;
    if !d.online {
        return Err(ApiError(409, "打印机未连接，无法读取画面。".into()));
    }
    if automatic && !d.eligible() {
        return Err(ApiError(409, "设备状态已变更，跳过自动检查。".into()));
    }
    let mut records = s.beds.latest.lock().unwrap();
    if let Some(c) = records.get(&id)
        && c.device == d
        && c.valid(&d.state, d.online)
        && (c.active() || (automatic && !c.due()))
    {
        return Ok((c.json(), None));
    }
    let key = Uuid::new_v4();
    let record = Check {
        request: key,
        frame: key,
        lighting: None,
        device: d.clone(),
        since: Instant::now(),
        status: "capturing",
        message: "正在获取本次画面".into(),
        captured: None,
        confirmed: None,
        jpeg: None,
    };
    let initial = record.json();
    let shared = s.clone();
    let printer_id = id.clone();
    let handle = thread::Builder::new()
        .name("bed-camera".into())
        .spawn(move || {
            let id = &printer_id;
            if let Err(error) = read_frame(&shared, id, key, &d) {
                shared.beds.update(id, key, |c| {
                    c.status = if c.jpeg.is_some() {
                        "uncertain"
                    } else {
                        "unavailable"
                    };
                    c.message = error.to_string();
                });
            }
        })?;
    records.insert(id, record);
    Ok((initial, Some(handle)))
}

fn current(s: &Shared, id: &str, key: Uuid, d: &Device) -> bool {
    let same = Device::read(s, id).is_ok_and(|latest| latest == *d);
    let mut records = s.beds.latest.lock().unwrap();
    let Some(c) = records.get(id).filter(|c| c.request == key) else {
        return false;
    };
    if !same || !c.valid(&d.state, d.online) {
        records.remove(id);
        return false;
    }
    true
}

fn read_frame(s: &Shared, id: &str, key: Uuid, d: &Device) -> Result<()> {
    if !current(s, id, key, d) {
        return Ok(());
    }
    let capture = || match d.adapter.as_str() {
        "bambu" => printer::camera_frame(s, id),
        "anycubic" => crate::anycubic::snapshot(s, id),
        _ => cloud::camera_frame(s, id),
    };
    let retry = || {
        let take = || {
            ensure!(current(s, id, key, d), "设备状态变化，请重新检查");
            capture()
        };
        match d.adapter.as_str() {
            "bambu" => printer::with_light(s, id, take),
            "anycubic" => crate::anycubic::with_light(s, id, take),
            _ => cloud::with_light(s, id, take),
        }
    };
    evaluate(s, id, key, d, capture()?, retry, |img| {
        s.beds.model.assess(img)
    })
}

fn evaluate(
    s: &Shared,
    id: &str,
    key: Uuid,
    d: &Device,
    bytes: Vec<u8>,
    retry: impl FnOnce() -> Result<Vec<u8>>,
    assess: impl Fn(&image::RgbImage) -> Result<(&'static str, String)>,
) -> Result<()> {
    use vision::Exposure;
    let mut retry = Some(retry);
    let mut scaled = vision::decode(&bytes)?;
    let mut bytes = bytes;
    loop {
        let stamp = now();
        if !current(s, id, key, d) {
            return Ok(());
        }
        let (status, message) = if d.pending || printing(&d.state) {
            ("printing", "设备有进行中的任务，仅显示当前画面。")
        } else if !at_rest(&d.state) {
            ("uncertain", "设备未确认空闲，请在完成后重新检查。")
        } else if d.low_bed {
            (
                "uncertain",
                "U1 热床已降到低位，画面未覆盖整盘，请在机旁核实。",
            )
        } else {
            match vision::exposure(&scaled) {
                Some(Exposure::Dark) => ("dark", "盘面太暗，无法确认是否已清空。"),
                Some(Exposure::Overexposed) => ("uncertain", "盘面过曝，请调整照明后刷新。"),
                Some(Exposure::Indistinct) => (
                    "uncertain",
                    "画面缺少可辨认的轮廓，请检查镜头是否被遮挡或失焦。",
                ),
                None => (
                    "checking",
                    "正在本机识别盘面，首次加载模型可能需要一些时间。",
                ),
            }
        };
        let accepted = s.beds.update(id, key, |c| {
            if retry.is_none() {
                c.frame = Uuid::new_v4();
                c.lighting = Some("used");
            }
            c.jpeg = Some(bytes);
            c.since = Instant::now();
            c.captured = Some(stamp);
            c.status = if status == "dark" { "checking" } else { status };
            c.message = message.into();
        });
        if !accepted {
            return Ok(());
        }
        let (status, message) = if status == "checking" {
            assess(&scaled)?
        } else {
            (status, message.to_owned())
        };
        if !current(s, id, key, d) {
            return Ok(());
        }
        if status == "dark"
            && d.eligible()
            && d.state != "failed"
            && let Some(retake) = retry.take()
        {
            if !s.beds.update(id, key, |c| {
                c.lighting = Some("retrying");
                c.message = "画面偏暗，正在尝试补光重拍。".into();
            }) {
                return Ok(());
            }
            let result = retake().and_then(|bytes| {
                let image = vision::decode(&bytes).context("补光画面无法读取，请重新检查")?;
                Ok((bytes, image))
            });
            if !current(s, id, key, d) {
                return Ok(());
            }
            match result {
                Ok((frame, image)) => {
                    bytes = frame;
                    scaled = image;
                    continue;
                }
                Err(err) => {
                    s.beds.update(id, key, |c| {
                        c.lighting = Some("failed");
                        c.status = "uncertain";
                        c.message = format!("盘面太暗，{err}");
                    });
                    return Ok(());
                }
            }
        }
        s.beds.update(id, key, |c| {
            if status == "dark" {
                c.status = "uncertain";
                c.message = if c.lighting == Some("used") {
                    "补光后画面仍太暗，请检查照明和镜头。".into()
                } else {
                    message
                };
            } else {
                c.status = status;
                c.message = message;
            }
        });
        return Ok(());
    }
}

// One background check at a time. Rebuild the eligible set on every tick rather
// than queueing frames that can go stale while the model is in use.
pub fn watch(s: &Shared) {
    let weak = Arc::downgrade(s);
    thread::spawn(move || {
        let mut cursor = String::new();
        let mut worker: Option<thread::JoinHandle<()>> = None;
        while let Some(s) = weak.upgrade() {
            let busy = worker.as_ref().is_some_and(|w| !w.is_finished());
            match poll(&s, &cursor, busy) {
                Ok(Some(id)) => {
                    cursor = id.clone();
                    match begin(&s, id, true) {
                        Ok((_, handle)) => worker = handle,
                        Err(e) if e.0 == 409 => (),
                        Err(e) => eprintln!("盘面检查未能启动 {}", e.1),
                    }
                }
                Ok(None) => (),
                Err(error) => eprintln!("盘面状态刷新失败 {error}"),
            }
            s.beds.model.release_idle();
            drop(s);
            thread::sleep(Duration::from_secs(2))
        }
    });
}

fn poll(s: &Shared, cursor: &str, busy: bool) -> Result<Option<String>> {
    let db = s.db()?;
    let mut q = db.prepare(DEVICES)?;
    let mut devices = q
        .query_map([], |r| Ok((r.get::<_, String>(4)?, Device::row(r)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    for (id, d) in &mut devices {
        if d.online {
            d.pending = library::pending(&db, id)?;
        }
    }
    let mut records = s.beds.latest.lock().unwrap();
    records.retain(|id, c| {
        devices
            .get(id)
            .is_some_and(|d| c.device == *d && c.valid(&d.state, d.online))
    });
    if busy || records.values().any(Check::active) {
        return Ok(None);
    }
    // Cycle through IDs, including when every camera is unavailable or a
    // recognition pass takes longer than the next retry interval.
    Ok(devices
        .iter()
        .filter(|(id, d)| d.eligible() && records.get(*id).is_none_or(Check::due))
        .map(|(id, _)| id)
        .min_by_key(|id| (id.as_str() <= cursor, *id))
        .cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(db: &rusqlite::Connection, id: &str) -> Result<()> {
        db.execute("INSERT INTO printers(id,serial,name,host,created_at,updated_at,online,mqtt_connected,state)
                   VALUES(?1,?1,?1,'127.0.0.1','','',1,1,'idle')",[id])?;
        Ok(())
    }

    fn test_frame(gray: Option<u8>) -> Result<Vec<u8>> {
        let image = image::RgbImage::from_fn(320, 240, |x, _| {
            let v = match gray {
                Some(n) => n,
                None if x % 8 < 4 => 65,
                None => 165,
            };
            image::Rgb([v; 3])
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&image)?;
        Ok(jpeg)
    }

    #[test]
    fn dark_frame_is_replaced_once_before_recognition() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        seed(&s.db()?, "p")?;
        let d = Device::read(&s, "p").unwrap();
        for first in [Some(0), None] {
            s.beds.mock_check("p", "idle", "capturing");
            let key = s.beds.latest.lock().unwrap()["p"].request;
            let original = s.beds.latest.lock().unwrap()["p"].frame;
            let captured = std::cell::Cell::new(false);
            evaluate(
                &s,
                "p",
                key,
                &d,
                test_frame(first)?,
                || {
                    let check = s.beds.summary("p", "idle", true);
                    assert_eq!(check["lighting"], "retrying");
                    assert_eq!(check["status"], "checking");
                    assert!(s.beds.take_clear("p", "idle").is_err());
                    captured.set(true);
                    test_frame(None)
                },
                |_| {
                    if captured.get() {
                        Ok(("present", "看到打印件".into()))
                    } else {
                        assert!(first.is_none());
                        Ok(("dark", "光线不足".into()))
                    }
                },
            )?;
            let check = s.beds.summary("p", "idle", true);
            assert_eq!(check["status"], "present");
            assert_eq!(check["lighting"], "used");
            assert_ne!(check["frame_id"], original.to_string());
            assert!(s.beds.take_clear("p", "idle").is_err());
        }
        Ok(())
    }

    #[test]
    fn failed_or_still_dark_retake_never_clears_the_bed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        seed(&s.db()?, "p")?;
        let d = Device::read(&s, "p").unwrap();
        for (retry, outcome) in [
            (test_frame(Some(0)), "used"),
            (Ok(vec![0]), "failed"),
            (Err(anyhow::anyhow!("未确认灯光状态")), "failed"),
        ] {
            s.beds.mock_check("p", "idle", "capturing");
            let key = s.beds.latest.lock().unwrap()["p"].request;
            evaluate(
                &s,
                "p",
                key,
                &d,
                test_frame(Some(0))?,
                || retry,
                |_| panic!("unusable frame"),
            )?;
            let check = s.beds.summary("p", "idle", true);
            assert_eq!(check["status"], "uncertain");
            assert_eq!(check["lighting"], outcome);
            assert!(check["frame_id"].is_string());
        }
        Ok(())
    }

    #[test]
    fn light_is_not_used_for_busy_devices_or_other_image_problems() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        let db = s.db()?;
        seed(&db, "p")?;
        for (state, gray) in [
            ("running", Some(0)),
            ("paused", Some(0)),
            ("prepare", Some(0)),
            ("failed", Some(0)),
            ("idle", Some(255)),
            ("idle", Some(144)),
            ("idle", None),
        ] {
            db.execute("UPDATE printers SET state=?", [state])?;
            s.beds.mock_check("p", state, "capturing");
            let key = s.beds.latest.lock().unwrap()["p"].request;
            let d = Device::read(&s, "p").unwrap();
            evaluate(
                &s,
                "p",
                key,
                &d,
                test_frame(gray)?,
                || panic!("unexpected light change"),
                |_| Ok(("clear", "未见残件".into())),
            )?;
            let check = s.beds.summary("p", state, true);
            assert!(check["lighting"].is_null());
            assert_eq!(check["status"] == "clear", gray.is_none());
        }
        Ok(())
    }

    #[test]
    fn manual_clear_only_for_the_same_uncertain_idle_check() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        let db = s.db()?;
        seed(&db, "p")?;
        db.execute("UPDATE printers SET adapter='moonraker',model='Snapmaker U1',state='finish',last_seen=?,payload_json=?",
            rusqlite::params![now(),json!({"idle_safe":true,"low_bed":true}).to_string()])?;
        let check = |status| {
            s.beds.mock_check("p", "finish", status);
            let mut records = s.beds.latest.lock().unwrap();
            let c = records.get_mut("p").unwrap();
            c.device = Device::load(&db, "p").unwrap();
            c.jpeg = None;
            c.captured = None;
            c.request.to_string()
        };
        let confirm = |key: &str| confirm_for_device(&s, "p", key);
        let status = || crate::devices::Availability::read(&s, &db, "p");
        for result in ["present", "capturing", "checking", "clear", "printing"] {
            assert!(confirm(&check(result)).is_err());
            assert!(status()?.manual_check_id.is_none());
        }
        let old = check("uncertain");
        let key = check("unavailable");
        assert!(confirm(&old).is_err());
        assert_eq!(status()?.manual_check_id.as_deref(), Some(key.as_str()));
        assert!(confirm(&key).is_ok());
        assert_eq!(status()?.code, "ready");
        assert_eq!(status()?.bed["status"], "manual");
        assert!(status()?.manual_check_id.is_none());
        assert!(confirm(&key).is_err());
        assert!(poll(&s, "", false)?.is_none());
        s.beds.take_clear("p", "finish")?;
        assert!(s.beds.take_clear("p", "finish").is_err());
        let key = check("uncertain");
        assert!(confirm(&key).is_ok());
        s.beds.latest.lock().unwrap().get_mut("p").unwrap().since -= TTL;
        assert_ne!(status()?.code, "ready");
        assert!(s.beds.take_clear("p", "finish").is_err());
        let key = check("uncertain");
        db.execute("UPDATE printers SET state='running'", [])?;
        assert!(confirm(&key).is_err());
        db.execute("UPDATE printers SET state='finish',online=0", [])?;
        assert!(confirm(&key).is_err());
        db.execute("UPDATE printers SET online=1", [])?;
        db.execute(
            "INSERT INTO library VALUES ('jobs','pending',?)",
            [json!({"printer_id":"p","status":"待设备确认"}).to_string()],
        )?;
        assert!(confirm(&key).is_err());
        Ok(())
    }

    #[test]
    fn stale_and_superseded_results_are_never_reused() {
        let m = Monitor::default();
        m.mock_check("p", "finish", "checking");
        let key = m.latest.lock().unwrap()["p"].request;
        m.update("p", Uuid::new_v4(), |c| c.status = "clear");
        assert_eq!(m.summary("p", "finish", true)["status"], "checking");
        m.update("p", key, |c| c.status = "present");
        assert_eq!(m.summary("p", "finish", true)["status"], "present");
        assert!(m.summary("p", "running", true).is_null());
        assert!(m.summary("p", "finish", false).is_null());
        m.latest.lock().unwrap().get_mut("p").unwrap().since -= TTL;
        assert!(m.summary("p", "finish", true).is_null());
        m.observe("p", "finish", true);
        assert!(m.latest.lock().unwrap().is_empty());
        m.mock_check("p", "idle", "checking");
        let key = m.latest.lock().unwrap()["p"].request;
        m.invalidate("p");
        assert!(!m.update("p", key, |c| c.status = "clear"));
        assert!(m.summary("p", "idle", true).is_null());
    }

    #[test]
    fn only_a_current_clear_frame_can_be_consumed_once() {
        let m = Monitor::default();
        for status in [
            "capturing",
            "checking",
            "present",
            "printing",
            "uncertain",
            "unavailable",
        ] {
            m.mock_check("p", "idle", status);
            assert!(m.take_clear("p", "idle").is_err());
        }
        m.mock_check("p", "idle", "clear");
        assert!(m.take_clear("p", "finish").is_err());
        m.latest.lock().unwrap().get_mut("p").unwrap().since -= TTL;
        assert!(m.take_clear("p", "idle").is_err());
        m.mock_check("p", "idle", "clear");
        m.latest.lock().unwrap().get_mut("p").unwrap().jpeg = None;
        assert!(m.take_clear("p", "idle").is_err());
        m.mock_check("p", "idle", "clear");
        m.latest.lock().unwrap().get_mut("p").unwrap().captured = None;
        assert!(m.take_clear("p", "idle").is_err());
        m.mock_check("p", "idle", "clear");
        thread::scope(|scope| {
            let one = scope.spawn(|| m.take_clear("p", "idle").is_ok());
            let two = scope.spawn(|| m.take_clear("p", "idle").is_ok());
            assert_ne!(one.join().unwrap(), two.join().unwrap());
        });
        assert!(m.summary("p", "idle", true).is_null());
    }

    #[test]
    fn initial_idle_completion_reconnect_and_expiry_are_eligible() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        let db = s.db()?;
        seed(&db, "p")?;
        let next = || poll(&s, "", false);
        assert_eq!(next()?.as_deref(), Some("p"));
        s.beds.mock_check("p", "idle", "clear");
        assert!(next()?.is_none());
        s.beds.latest.lock().unwrap().get_mut("p").unwrap().since -= TTL;
        assert_eq!(next()?.as_deref(), Some("p"));
        s.beds.mock_check("p", "idle", "clear");
        for state in [
            "prepare",
            "running",
            "pause",
            "paused",
            "unknown",
            "正在调平",
        ] {
            db.execute("UPDATE printers SET state=?", [state])?;
            assert!(next()?.is_none());
            assert!(s.beds.latest.lock().unwrap().is_empty());
        }
        for state in ["finish", "failed", "已取消", "idle"] {
            db.execute("UPDATE printers SET state=?", [state])?;
            assert_eq!(next()?.as_deref(), Some("p"));
            s.beds.mock_check("p", state, "clear");
            assert!(next()?.is_none());
        }
        for (online, mqtt) in [(false, true), (true, false)] {
            db.execute(
                "UPDATE printers SET online=?,mqtt_connected=?",
                (online, mqtt),
            )?;
            assert!(next()?.is_none());
            assert!(s.beds.latest.lock().unwrap().is_empty());
            db.execute("UPDATE printers SET online=1,mqtt_connected=1", [])?;
            assert_eq!(next()?.as_deref(), Some("p"));
            s.beds.mock_check("p", "idle", "clear");
        }
        s.beds.observe("p", "running", true);
        s.beds.observe("p", "idle", true);
        assert_eq!(next()?.as_deref(), Some("p"));
        s.beds.mock_check("p", "idle", "clear");
        s.beds.observe("p", "idle", false);
        assert_eq!(next()?.as_deref(), Some("p"));
        Ok(())
    }

    #[test]
    fn skips_pending_jobs_and_invalidates_changes_during_capture() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        let db = s.db()?;
        seed(&db, "p")?;
        s.beds.mock_check("p", "idle", "checking");
        let key = s.beds.latest.lock().unwrap()["p"].request;
        let before = Device::read(&s, "p").unwrap();
        assert!(current(&s, "p", key, &before));
        db.execute(
            "INSERT INTO library(kind,id,record) VALUES('jobs','x',?)",
            [json!({"printer_id":"p","status":"待设备确认"}).to_string()],
        )?;
        assert!(!current(&s, "p", key, &before));
        assert!(!s.beds.update("p", key, |c| c.status = "clear"));
        assert!(poll(&s, "", false)?.is_none());
        db.execute("DELETE FROM library WHERE id='x'", [])?;
        assert_eq!(poll(&s, "", false)?.as_deref(), Some("p"));
        s.beds.mock_check("p", "idle", "clear");
        db.execute("UPDATE printers SET host='127.0.0.2'", [])?;
        assert_eq!(poll(&s, "", false)?.as_deref(), Some("p"));
        assert!(s.beds.latest.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn rotation_is_bounded_and_only_checks_supported_devices() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = crate::AppState::init(dir.path().into(), true)?;
        let db = s.db()?;
        for id in ["a", "b", "c", "d", "e"] {
            seed(&db, id)?;
        }
        db.execute("UPDATE printers SET adapter='anycubic' WHERE id='b'", [])?;
        db.execute(
            "UPDATE printers SET adapter='moonraker',model='Snapmaker U1' WHERE id='c'",
            [],
        )?;
        db.execute(
            "UPDATE printers SET adapter='moonraker',model='other' WHERE id='d'",
            [],
        )?;
        db.execute("UPDATE printers SET host='' WHERE id='e'", [])?;
        assert!(poll(&s, "", true)?.is_none());
        for (cursor, next) in [("", "a"), ("a", "b"), ("b", "c"), ("c", "a")] {
            assert_eq!(poll(&s, cursor, false)?.as_deref(), Some(next));
        }
        s.beds.mock_check("a", "idle", "checking");
        assert!(poll(&s, "", false)?.is_none());
        for (status, wait) in [("present", 60), ("uncertain", 120), ("unavailable", 120)] {
            s.beds.mock_check("a", "idle", status);
            assert_eq!(poll(&s, "", false)?.as_deref(), Some("b"));
            s.beds.latest.lock().unwrap().get_mut("a").unwrap().since -= Duration::from_secs(wait);
            assert_eq!(poll(&s, "", false)?.as_deref(), Some("a"));
        }
        Ok(())
    }
}
