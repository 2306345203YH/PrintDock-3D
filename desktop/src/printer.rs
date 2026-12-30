pub mod ams;
mod camera;
mod ftps;
mod light;
pub mod storage;
mod task_file;
mod tls;
pub use camera::camera_frame;
pub(crate) use camera::decode_frame;
pub use light::with_light;
pub use task_file::{print_file, task};
pub(crate) use tls::studio_identity;

use crate::{Shared, now, secret};
use anyhow::{Context, Result, bail, ensure};
use rumqttc::{
    Client, Event, Incoming, MqttOptions, Outgoing, QoS, RecvTimeoutError, SubscribeReasonCode,
    TlsConfiguration, Transport,
};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    net::IpAddr,
    path::Path,
    sync::{Arc, Condvar, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const CLOUD_REPORT_TTL: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct Links(Mutex<HashMap<String, Arc<Link>>>);

struct Link {
    id: String,
    serial: String,
    host: String,
    local: bool,
    username: String,
    password: String,
    live: Mutex<Live>,
    changed: Condvar,
    operation: Mutex<Option<Instant>>,
}

#[derive(Default)]
struct Live {
    stopped: bool,
    client: Option<Client>,
    report: Map<String, Value>,
    cloud_expiry: Option<Instant>,
    blocked: bool,
    fresh: u64,
    light_reports: u64,
    sequence: String,
    packet: Option<u16>,
    ack: bool,
    reply: Option<String>,
}

fn local_ip(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v)) => {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || matches!(v.octets(), [100, 64..=127, _, _])
        }
        Ok(IpAddr::V6(v)) => v.is_unique_local() || v.is_loopback() || v.is_unicast_link_local(),
        Err(_) => false,
    }
}

// Validate Studio's exact per-device credential once. A stale record must not
// replace a working binding or start a background loop of failed logins.
pub fn verify_studio(host: &str, serial: &str, code: &str) -> Result<()> {
    ensure!(local_ip(host), "只允许连接本机局域网的打印机");
    let mut options =
        MqttOptions::new(format!("printdock-{}", Uuid::new_v4().simple()), host, 8883);
    options
        .set_credentials("bblp", code)
        .set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(
            tls::config(Some(serial))?,
        )));
    let (_client, mut conn) = Client::new(options, 1);
    let event = conn
        .recv_timeout(Duration::from_secs(6))
        .map_err(|_| anyhow::anyhow!("未收到设备登录确认，请检查设备网络"))?
        .context("设备证书或保存访问码验证失败，请核对本机 LAN 访问码")?;
    ensure!(
        matches!(event, Event::Incoming(Incoming::ConnAck(_))),
        "设备未确认登录"
    );
    Ok(())
}

pub fn start(state: &Shared, id: &str) -> Result<()> {
    let mut links = state.links.0.lock().unwrap();
    if let Some(old) = links.remove(id) {
        old.shutdown();
    }
    state.beds.invalidate(id);
    let db = state.db()?;
    let (serial, mut host, account): (String, String, Option<String>) = db.query_row(
        "SELECT serial,host,account_id FROM printers WHERE id=? AND adapter='bambu'",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    unavailable(&db, id, "等待连接", "")?;
    ensure!(
        !serial.is_empty() && serial.bytes().all(|v| v.is_ascii_alphanumeric()),
        "设备序列号无效"
    );
    let local = !host.is_empty();
    let (username, password) = if local {
        ensure!(local_ip(&host), "仅支持局域网地址");
        let code = secret(state, "printers", id)?.context("缺少设备访问码")?;
        (
            "bblp".to_owned(),
            code.as_str().context("访问码无效")?.to_owned(),
        )
    } else {
        let account = account.context("缺少云端账号")?;
        let auth = secret(state, "accounts", &account)?.context("请重新登录拓竹账号")?;
        host = match auth["region"].as_str() {
            Some("China") => "cn.mqtt.bambulab.com",
            Some("AsiaPacific" | "Europe" | "NorthAmerica" | "Other") => "us.mqtt.bambulab.com",
            _ => bail!("未知的拓竹账号区域"),
        }
        .to_owned();
        (
            auth["username"]
                .as_str()
                .context("缺少 MQTT 用户名")?
                .to_owned(),
            auth["token"]
                .as_str()
                .context("请重新登录拓竹账号")?
                .to_owned(),
        )
    };
    ensure!(
        !username.is_empty() && !password.is_empty() && !password.contains(['\r', '\n', '\0']),
        "无效的连接凭据"
    );
    let link = Arc::new(Link {
        id: id.to_owned(),
        serial,
        host,
        local,
        username,
        password,
        live: Mutex::default(),
        changed: Condvar::new(),
        operation: Mutex::default(),
    });
    let weak = Arc::downgrade(state);
    let worker = link.clone();
    thread::Builder::new()
        .name("printer-mqtt".into())
        .spawn(move || worker.run(weak))?;
    links.insert(id.to_owned(), link);
    Ok(())
}

pub fn stop(state: &Shared, id: &str) {
    let mut links = state.links.0.lock().unwrap();
    if let Some(link) = links.remove(id) {
        link.shutdown();
        state.beds.invalidate(id);
        if let Err(err) = state
            .db()
            .and_then(|db| unavailable(&db, id, "等待连接", ""))
        {
            eprintln!("更新断开状态失败 {err}");
        }
    }
}

// The dashboard and camera worker both use mqtt_connected as *device*
// availability. A broker subscription alone says nothing about a cloud printer.
pub(super) fn unavailable(db: &Connection, id: &str, status: &str, error: &str) -> Result<()> {
    db.execute(
        "UPDATE printers SET mqtt_connected=0, online=0, firmware_control=0,
        state=?, connection_error=?, updated_at=?, progress=0, current_layer=0, total_layers=0,
        nozzle_temp=NULL, nozzle_target=NULL, bed_temp=NULL, bed_target=NULL, payload_json='{}'
        WHERE id=? AND adapter='bambu'",
        params![status, error, now(), id],
    )?;
    Ok(())
}

impl Link {
    fn shutdown(&self) {
        let mut live = self.live.lock().unwrap();
        live.stopped = true;
        if let Some(client) = live.client.take() {
            let _ = client.try_disconnect();
        }
        self.changed.notify_all();
    }

    fn run(&self, state: Weak<crate::AppState>) {
        loop {
            if self.live.lock().unwrap().stopped || state.strong_count() == 0 {
                return;
            }
            // Never replay a queued physical command across a reconnect.
            let result = self.session(&state);
            let mut live = self.live.lock().unwrap();
            if live.stopped {
                return;
            }
            *live = Live::default();
            self.changed.notify_all();
            let Some(app) = state.upgrade() else { return };
            app.beds.invalidate(&self.id);
            let msg = result
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "MQTT 连接中断".into());
            if let Err(err) = app
                .db()
                .and_then(|db| unavailable(&db, &self.id, "等待连接", &msg))
            {
                eprintln!("保存连接状态失败 {err}");
            }
            drop(app);
            drop(
                self.changed
                    .wait_timeout_while(live, Duration::from_secs(5), |s| !s.stopped)
                    .unwrap(),
            );
        }
    }

    fn session(&self, state: &Weak<crate::AppState>) -> Result<()> {
        let topic = format!("device/{}/report", self.serial);
        let mut options = MqttOptions::new(
            format!("printdock-{}", Uuid::new_v4().simple()),
            &self.host,
            8883,
        );
        let config = tls::config(self.local.then_some(&self.serial))?;
        options
            .set_credentials(&self.username, &self.password)
            .set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(config)))
            .set_keep_alive(Duration::from_secs(30))
            .set_max_packet_size(2 * 1024 * 1024, 64 * 1024);
        let (client, mut conn) = Client::new(options, 16);
        loop {
            // The LAN broker lives on the printer. Cloud keepalives only
            // confirm the remote broker, so expire silent cloud devices even
            // while the socket remains connected and subscribed.
            let deadline = self.live.lock().unwrap().cloud_expiry;
            let event = if let Some(deadline) = deadline {
                match conn.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => bail!("MQTT 连接已关闭"),
                }
            } else {
                Some(
                    conn.recv()
                        .map_err(|_| anyhow::anyhow!("MQTT 连接已关闭"))?,
                )
            };
            let Some(app) = state.upgrade() else {
                return Ok(());
            };
            let mut s = self.live.lock().unwrap();
            if s.stopped {
                return Ok(());
            }
            s.expire(&app, &self.id, Instant::now())?;
            let Some(event) = event else { continue };
            match event.context("MQTT 连接失败，请检查证书、访问码或账号授权")? {
                Event::Incoming(Incoming::ConnAck(_)) => {
                    client
                        .try_subscribe(&topic, QoS::AtMostOnce)
                        .context("MQTT 订阅失败")?;
                }
                Event::Incoming(Incoming::SubAck(sub)) => {
                    ensure!(
                        !sub.return_codes.contains(&SubscribeReasonCode::Failure),
                        "设备拒绝 MQTT 订阅"
                    );
                    unavailable(&app.db()?, &self.id, "等待设备上报", "")?;
                    s.client = Some(client.clone());
                    if self.local {
                        self.pushall(&client)?;
                    }
                }
                Event::Incoming(Incoming::Publish(p)) if p.topic == topic && !p.retain => {
                    if let Ok(data) = serde_json::from_slice::<Value>(&p.payload) {
                        s.update(&app, self, &data).context("保存设备上报失败")?;
                    }
                }
                Event::Outgoing(Outgoing::Publish(pkid)) if pkid != 0 => s.packet = Some(pkid),
                Event::Incoming(Incoming::PubAck(ack)) if s.packet == Some(ack.pkid) => {
                    s.ack = true
                }
                _ => continue,
            }
            self.changed.notify_all();
        }
    }

    fn publish(&self, client: &Client, payload: Value, qos: QoS) -> Result<()> {
        client
            .try_publish(
                format!("device/{}/request", self.serial),
                qos,
                false,
                payload.to_string(),
            )
            .context("MQTT 请求未能发送")
    }

    fn pushall(&self, client: &Client) -> Result<()> {
        self.publish(
            client,
            json!({"pushing":{"sequence_id":"0","command":"pushall","version":1,"push_target":1}}),
            QoS::AtMostOnce,
        )
    }

    fn snapshot(&self, nozzle: &str) -> Result<()> {
        let s = self.live.lock().unwrap();
        let client = s.authorized(self.local)?;
        let before = s.fresh;
        // The P1P sends frequent deltas and should not receive repeated pushall requests.
        if !self.serial.starts_with("01S") || !s.report.contains_key("nozzle_diameter") {
            self.pushall(client)?;
        }
        let (s, _) = self
            .changed
            .wait_timeout_while(s, Duration::from_secs(6), |s| {
                s.client.is_some() && !s.blocked && s.fresh == before
            })
            .unwrap();
        s.authorized(self.local)?;
        ensure!(s.fresh != before, "未收到打印机的新状态及喷嘴直径");
        s.check_ready(nozzle)
    }

    fn enqueue(&self, s: &mut Live, mut payload: Value) -> Result<()> {
        let section = if payload.get("system").is_some() {
            "system"
        } else {
            "print"
        };
        s.sequence = (Uuid::new_v4().as_u128() % 1_000_000_000 + 1).to_string();
        payload[section]["sequence_id"] = json!(s.sequence);
        s.packet = None;
        s.ack = false;
        s.reply = None;
        self.publish(s.authorized(self.local)?, payload, QoS::AtLeastOnce)
    }

    fn issue(&self, payload: Value, nozzle: Option<&str>) -> Result<String> {
        let mut s = self.live.lock().unwrap();
        s.authorized(self.local)?;
        if let Some(n) = nozzle {
            s.check_ready(n)?;
        } else if let Some(cmd) = payload["print"]["command"].as_str() {
            ensure!(s.permits(cmd), "当前状态不适合执行该命令");
        }
        self.enqueue(&mut s, payload)?;
        let (s, _) = self
            .changed
            .wait_timeout_while(s, Duration::from_secs(5), |s| {
                s.client.is_some() && s.reply.is_none() && (!s.ack || nozzle.is_some())
            })
            .unwrap();
        match s.reply.as_deref() {
            Some("fail" | "failed" | "error") => {
                bail!("设备拒绝命令，请检查固件授权、设备状态和耗材")
            }
            Some("success") => Ok("打印机已接收命令，实际开打和进度请查看设备状态。".into()),
            _ if s.ack => Ok("已收到 MQTT 回执，尚未确认开打，请查看设备状态。".into()),
            _ if nozzle.is_some() => Ok("启动回执超时，结果未知，请检查设备，勿重复发送。".into()),
            _ => bail!("未收到控制回执，请检查设备状态"),
        }
    }
}

// Bambu Studio resource model ID, printer serial prefix and display name.
const MODELS: &[(&str, &str, &str)] = &[
    ("00M", "BL-P001", "X1 Carbon"),
    ("00W", "BL-P002", "X1"),
    ("03W", "C13", "X1E"),
    ("01S", "C11", "P1P"),
    ("01P", "C12", "P1S"),
    ("030", "N1", "A1 mini"),
    ("039", "N2S", "A1"),
    ("22E", "N7", "P2S"),
    ("093", "O1S", "H2S"),
    ("094", "O1D", "H2D"),
    ("239", "O1E", "H2D Pro"),
    ("31B", "O1C", "H2C"),
    ("20P", "N6", "X2D"),
    ("26A", "N9", "A2L"),
    ("32X", "N10", "H3C"),
    ("331", "N11", "P3C"),
];

fn model_key(value: &str) -> String {
    let key = value.replace(['-', ' ', '\t'], "").to_ascii_lowercase();
    match key.strip_prefix("bambulab").unwrap_or(&key) {
        "x1c" => "x1carbon".into(),
        s => s.into(),
    }
}

pub fn machine_name(serial: &str, model: &str) -> Option<String> {
    let key = model_key(model);
    MODELS
        .iter()
        .find(|(prefix, _, _)| serial.starts_with(prefix))
        .or_else(|| {
            MODELS
                .iter()
                .find(|(_, code, name)| key == model_key(code) || key == model_key(name))
        })
        .map(|(_, _, name)| format!("Bambu Lab {name}"))
}

fn writable(state: &Shared, id: &str) -> Result<Arc<Link>> {
    let link = state
        .links
        .0
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .context("设备尚未连接")?;
    link.live.lock().unwrap().authorized(link.local)?;
    let current: bool = state.db()?.query_row("SELECT EXISTS(SELECT 1 FROM printers
        WHERE id=? AND serial=? AND host=? AND adapter='bambu' AND firmware_control=1 AND mqtt_connected=1)",
        params![id,link.serial,link.host], |r|r.get(0))?;
    ensure!(current && local_ip(&link.host), "设备连接信息或授权已变化");
    Ok(link)
}

pub fn command(state: &Shared, id: &str, command: &str) -> Result<()> {
    let link = writable(state, id)?;
    let _busy = link
        .operation
        .try_lock()
        .map_err(|_| anyhow::anyhow!("该设备正在接收其他命令"))?;
    let payload = match command {
        "pause" | "resume" | "stop" => json!({"print":{"command":command}}),
        "light_on" | "light_off" => light::payload(command == "light_on"),
        _ => bail!("不支持该控制命令"),
    };
    link.issue(payload, None)?;
    Ok(())
}

fn project(serial: &str, machine: &str, name: &str) -> Result<Value> {
    let code = ams::check_machine(serial, machine)?;
    let id = job_id(name).context("无效的切片任务")?;
    ensure!(name == format!("{id}.gcode.3mf"), "无效的切片文件名");
    let root = if matches!(code, "N7" | "O1S") {
        "ftp:///"
    } else {
        "file:///sdcard/"
    };
    let (on, off) = if code == "O1S" {
        (json!(1), json!(0))
    } else {
        (json!(true), json!(false))
    };
    Ok(json!({"print":{
        "command":"project_file", "param":"Metadata/plate_1.gcode",
        "project_id":"0", "profile_id":"0", "task_id":"0", "subtask_id":"0",
        "subtask_name":format!("PrintDock-{id}"), "file":name, "url":format!("{root}{name}"),
        "md5":"", "bed_type":"auto", "bed_leveling":on, "bed_levelling":on,
        "flow_cali":off, "vibration_cali":off, "layer_inspect":off,
        "timelapse":false, "use_ams":false, "ams_mapping":[-1],
        "ams_mapping2":[{"ams_id":255,"slot_id":0}],
    }}))
}

pub fn send(
    state: &Shared,
    id: &str,
    path: &Path,
    machine: &str,
    nozzle: &str,
    plan: &ams::Plan,
) -> Result<String> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("缺少切片文件名")?;
    submit(state, id, machine, nozzle, plan, name, Source::Upload(path))
}

enum Source<'a> {
    Upload(&'a Path),
    Stored(&'a storage::Entry, usize, &'a str),
}

fn submit(
    state: &Shared,
    id: &str,
    machine: &str,
    nozzle: &str,
    plan: &ams::Plan,
    name: &str,
    source: Source<'_>,
) -> Result<String> {
    let link = writable(state, id)?;
    let mut last = link
        .operation
        .try_lock()
        .map_err(|_| anyhow::anyhow!("该设备正在接收其他任务"))?;
    ensure!(
        last.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)),
        "刚发送过启动请求，请先核对设备，勿重复打印"
    );
    link.snapshot(nozzle)?;
    plan.payload(&link.live.lock().unwrap(), &link.serial, machine, name)?;
    match source {
        Source::Upload(path) => {
            ftps::upload(&link, path, name).map_err(|e| anyhow::anyhow!("打印文件上传失败，{e}"))?
        }
        Source::Stored(entry, _, sha256) => entry.verify(&link, sha256)?,
    }
    link.snapshot(nozzle)?;
    ensure!(
        Arc::ptr_eq(&link, &writable(state, id)?),
        "设备连接已替换，未启动打印"
    );
    let mut payload = plan.payload(&link.live.lock().unwrap(), &link.serial, machine, name)?;
    if let Source::Stored(entry, plate, _) = source {
        entry.select(&mut payload, plate, storage::has_internal(&link))?;
    }
    *last = Some(Instant::now());
    link.issue(payload, Some(nozzle))
}

fn requires_signature(report: &Map<String, Value>) -> bool {
    // ha-bambulab #2206: A1 01.08 reports authorization in numeric flag3
    // bit 4 when fun is empty. Bit 16 describes external filament change.
    // Keep unknown/malformed capability reports read-only.
    match report.get("fun") {
        Some(Value::String(v)) if !v.is_empty() => {
            u64::from_str_radix(v.strip_prefix("0x").unwrap_or(v), 16)
                .ok()
                .is_none_or(|bits| bits & 0x2000_0000 != 0)
        }
        Some(Value::Number(n)) => n.as_u64().is_none_or(|bits| bits & 0x2000_0000 != 0),
        None | Some(Value::Null | Value::String(_)) => report
            .get("flag3")
            .and_then(Value::as_u64)
            .is_none_or(|bits| bits & 0x10 != 0),
        _ => true,
    }
}

fn text_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn job_id(name: &str) -> Option<&str> {
    let name = name.strip_prefix("PrintDock-").unwrap_or(name);
    let id = name.strip_suffix(".gcode.3mf").unwrap_or(name);
    let uuid = Uuid::parse_str(id).ok()?;
    (id == uuid.simple().to_string() || id == uuid.hyphenated().to_string()).then_some(id)
}

impl Live {
    fn expire(&mut self, app: &Shared, id: &str, now: Instant) -> Result<()> {
        if self.cloud_expiry.is_some_and(|t| now >= t) {
            self.offline(app, id, "设备上报已超时")?;
        }
        Ok(())
    }

    fn offline(&mut self, app: &Shared, id: &str, state: &str) -> Result<()> {
        self.cloud_expiry = None;
        self.report.clear();
        self.blocked = true;
        app.beds.invalidate(id);
        unavailable(&app.db()?, id, state, "")
    }

    fn status(&self) -> Option<String> {
        self.report
            .get("gcode_state")?
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase())
    }

    fn permits(&self, command: &str) -> bool {
        matches!(
            (command, self.status().as_deref()),
            ("pause" | "stop", Some("running" | "prepare"))
                | ("resume" | "stop", Some("pause" | "paused"))
        )
    }

    fn authorized(&self, local: bool) -> Result<&Client> {
        ensure!(
            local && !self.stopped && !self.blocked && self.status().is_some_and(|s| !s.is_empty()),
            "需要已授权的拓竹局域网连接，云端和要求官方签名的固件仅支持查看"
        );
        self.client.as_ref().context("设备连接已断开")
    }

    fn check_ready(&self, nozzle: &str) -> Result<()> {
        ensure!(
            matches!(self.status().as_deref(), Some("idle" | "finish")),
            "设备未空闲，无法打印"
        );
        if let Some(v) = self.report.get("print_error").filter(|v| !v.is_null()) {
            ensure!(
                text_value(v).as_deref() == Some("0"),
                "请先在打印机上处理设备错误"
            );
        }
        let diameter = self
            .report
            .get("nozzle_diameter")
            .and_then(text_value)
            .context("缺少喷嘴直径")?;
        ensure!(
            matches!(nozzle, "0.2" | "0.4" | "0.6" | "0.8")
                && diameter.trim_end_matches('0') == nozzle,
            "设备喷嘴直径与切片不一致"
        );
        Ok(())
    }

    fn merge(&mut self, delta: &Map<String, Value>, p1p: bool) -> bool {
        let changed = ["gcode_state", "subtask_name"]
            .iter()
            .any(|&k| delta.contains_key(k) && self.report.get(k) != delta.get(k));
        if delta.contains_key("lights_report")
            && delta.get("command").is_none_or(|cmd| cmd == "push_status")
            && !delta.contains_key("result")
        {
            self.light_reports += 1;
        }
        self.report.extend(delta.clone());
        self.blocked = requires_signature(&self.report);
        if delta.contains_key("gcode_state") && delta.contains_key("nozzle_diameter")
            || p1p
                && delta.get("command").is_some_and(|c| c == "push_status")
                && self.report.contains_key("nozzle_diameter")
        {
            self.fresh += 1;
        }
        changed
    }

    fn update(&mut self, app: &Shared, link: &Link, data: &Value) -> Result<()> {
        if !link.local && data["event"]["event"] == "client.disconnected" {
            return self.offline(app, &link.id, "设备离线");
        }
        if let Some(firmware) = data["info"]["module"]
            .as_array()
            .and_then(|list| list.iter().find(|m| m["name"] == "ota"))
            .and_then(|m| m["sw_ver"].as_str())
            .filter(|s| !s.is_empty())
        {
            app.db()?.execute(
                "UPDATE printers SET firmware=? WHERE id=?",
                params![firmware, link.id],
            )?;
        }
        for k in ["print", "system"] {
            let r = &data[k];
            if r["command"] != "push_status"
                && r.get("result").is_some()
                && !self.sequence.is_empty()
                && text_value(&r["sequence_id"]).as_ref() == Some(&self.sequence)
            {
                self.reply = r["result"].as_str().map(str::to_ascii_lowercase);
            }
        }
        let p = data.get("print").unwrap_or(data);
        let Some(delta) = p.as_object() else {
            return Ok(());
        };
        if !delta.contains_key("gcode_state")
            && (data.get("print").is_none()
                || delta.contains_key("result") && p["command"] != "push_status")
        {
            return Ok(());
        }
        let state = p["gcode_state"]
            .as_str()
            .map(|v| v.trim().to_ascii_lowercase());
        if !link.local {
            if p.get("command").is_some_and(|cmd| cmd != "push_status") {
                return Ok(());
            }
            if matches!(state.as_deref(), Some("offline" | "disconnected")) || p["online"] == false
            {
                return self.offline(app, &link.id, "设备离线");
            }
        }
        // A sparse status report may only carry sensor readings. Empty
        // reports, command echoes and acknowledgements cannot establish or
        // extend cloud presence.
        let telemetry = state
            .as_deref()
            .is_some_and(|v| !matches!(v, "" | "unknown"))
            || [
                "nozzle_temper",
                "bed_temper",
                "mc_percent",
                "progress",
                "layer_num",
            ]
            .iter()
            .any(|k| number(delta, k).is_some());
        if !telemetry && !link.local {
            return Ok(());
        }
        let new_job = ["task_id", "subtask_id", "lan_task_id", "gcode_start_time"]
            .iter()
            .any(|&k| delta.contains_key(k) && self.report.get(k) != delta.get(k));
        let changed = self.merge(delta, link.serial.starts_with("01S"));
        // LAN capability flags can arrive before the first state report.
        // Retain them for authorization without advertising availability.
        if !telemetry && self.status().is_none() {
            return Ok(());
        }
        if new_job || changed {
            app.beds.invalidate(&link.id);
        }
        if !link.local {
            self.cloud_expiry = Some(Instant::now() + CLOUD_REPORT_TTL);
        }
        self.persist(&app.db()?, &link.id, link.local)?;
        if link.local
            && changed
            && let Some(status) = self.status()
            && (delta.contains_key("gcode_state")
                || matches!(status.as_str(), "running" | "prepare"))
            && let Some(task) = self
                .report
                .get("subtask_name")
                .and_then(Value::as_str)
                .and_then(job_id)
        {
            crate::library::report_print(app, task, &link.id, &status)?;
        }
        Ok(())
    }

    fn persist(&self, db: &Connection, id: &str, local: bool) -> Result<()> {
        let status = self.status();
        let p = &self.report;
        let progress = number(p, "mc_percent").or_else(|| number(p, "progress"));
        let view = json!({
            "state":status,"progress":progress,"stage":p.get("mc_print_stage"),
            "nozzle_diameter":number(p,"nozzle_diameter"),"subtask_name":p.get("subtask_name"),
            "print_error":p.get("print_error"),"sdcard":p.get("sdcard"),
            "wifi_signal":p.get("wifi_signal"),"lights":p.get("lights_report"),
            "ams":p.get("ams").and_then(|a|a.get("ams")).and_then(Value::as_array),
        });
        db.execute(
            "UPDATE printers SET online=1, mqtt_connected=1, state=coalesce(?1,'等待状态'),
            progress=coalesce(?2,progress), current_layer=coalesce(?3,current_layer),
            total_layers=coalesce(?4,total_layers), nozzle_temp=?5, nozzle_target=?6,
            bed_temp=?7, bed_target=?8, firmware_control=?9, last_seen=?10, updated_at=?10,
            payload_json=?11, connection_error='' WHERE id=?12",
            params![
                status,
                progress,
                number(p, "layer_num"),
                number(p, "total_layer_num"),
                number(p, "nozzle_temper"),
                number(p, "nozzle_target_temper"),
                number(p, "bed_temper"),
                number(p, "bed_target_temper"),
                self.authorized(local).is_ok(),
                now(),
                view.to_string(),
                id
            ],
        )?;
        Ok(())
    }
}

fn number(report: &Map<String, Value>, key: &str) -> Option<f64> {
    let value = report.get(key)?;
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_presence_requires_fresh_device_reports_and_expires_without_losing_lan() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = crate::AppState::init(dir.path().into(), true)?;
        let db = app.db()?;
        db.execute("INSERT INTO printers(id,serial,name,created_at,updated_at) VALUES('id','01P','test','x','x')",[])?;
        let mut link = Link {
            id: "id".into(),
            serial: "01P".into(),
            host: "example.invalid".into(),
            local: false,
            username: "test".into(),
            password: "test".into(),
            live: Mutex::default(),
            changed: Condvar::new(),
            operation: Mutex::default(),
        };
        let mut live = Live::default();
        let is_online = || {
            db.query_row(
                "SELECT online AND mqtt_connected FROM printers WHERE id='id'",
                [],
                |r| r.get::<_, bool>(0),
            )
        };
        unavailable(&db, "id", "等待设备上报", "")?;
        for data in [
            json!({"event":{"event":"client.connected"}}),
            json!({"print":{}}),
            json!({"print":{"command":"push_status","sequence_id":"4"}}),
            json!({"print":{"command":"project_file","result":"success","gcode_state":"RUNNING"}}),
            json!({"print":{"command":"push_status","nozzle_temper":"NaN"}}),
        ] {
            live.update(&app, &link, &data)?;
            assert!(!is_online()?);
            assert!(live.cloud_expiry.is_none());
        }
        let report = json!({"print":{"command":"push_status","gcode_state":"RUNNING","bed_temper":60,
            "mc_percent":16,"sdcard":false,"print_error":17,"layer_num":2,"total_layer_num":30}});
        live.update(&app, &link, &report)?;
        assert!(is_online()?);
        let payload: String =
            db.query_row("SELECT payload_json FROM printers", [], |r| r.get(0))?;
        let payload: Value = serde_json::from_str(&payload)?;
        assert_eq!(payload["print_error"], 17);
        assert_eq!(payload["sdcard"], false);
        let deadline = live.cloud_expiry.unwrap();
        live.update(
            &app,
            &link,
            &json!({"print":{"command":"pause","result":"success"}}),
        )?;
        assert_eq!(live.cloud_expiry, Some(deadline));
        live.expire(&app, &link.id, deadline - Duration::from_secs(1))?;
        assert!(is_online()?);
        live.expire(&app, &link.id, deadline)?;
        assert!(!is_online()?);
        assert!(live.report.is_empty());
        assert!(db.query_row("SELECT last_seen IS NOT NULL AND firmware_control=0 AND payload_json='{}'
            AND bed_temp IS NULL AND progress=0 AND total_layers=0 AND current_layer=0 FROM printers",[],|r|r.get::<_,bool>(0))?);
        live.update(
            &app,
            &link,
            &json!({"print":{"command":"push_status","nozzle_temper":"24.0"}}),
        )?;
        assert!(is_online()?);
        assert!(live.status().is_none());
        live.update(
            &app,
            &link,
            &json!({"event":{"event":"client.disconnected"}}),
        )?;
        assert!(!is_online()?);
        link.local = true;
        live.update(&app, &link, &report)?;
        live.expire(&app, &link.id, deadline + CLOUD_REPORT_TTL)?;
        assert!(is_online()?);
        Ok(())
    }

    #[test]
    fn address_restrictions() {
        for ip in [
            "192.168.2.33",
            "172.17.0.1",
            "10.0.0.2",
            "100.64.1.2",
            "fd00::1",
        ] {
            assert!(local_ip(ip));
        }
        for ip in [
            "8.8.8.8",
            "100.128.0.1",
            "example.com",
            "fe80::1:8883/",
            "192.168.1.1:990",
        ] {
            assert!(!local_ip(ip));
        }
    }

    #[test]
    fn machine_must_match_serial_and_supported_model() {
        assert_eq!(
            machine_name("01P000", "N1").as_deref(),
            Some("Bambu Lab P1S")
        );
        assert_eq!(
            machine_name("", "X1C").as_deref(),
            Some("Bambu Lab X1 Carbon")
        );
        assert_eq!(machine_name("", "N1").as_deref(), Some("Bambu Lab A1 mini"));
        assert!(machine_name("", "unknown").is_none());
        let name = "abcdef1234567890abcdef1234567890.gcode.3mf";
        let project_p1s = project("01P000", "Bambu Lab P1S", name).unwrap();
        assert_eq!(project_p1s["print"]["param"], "Metadata/plate_1.gcode");
        assert_eq!(
            project_p1s["print"]["url"],
            format!("file:///sdcard/{name}")
        );
        assert_eq!(project_p1s["print"]["bed_leveling"], true);
        assert_eq!(project_p1s["print"]["use_ams"], false);
        let h2s = project("093000", "O1S", name).unwrap();
        assert_eq!(h2s["print"]["url"], format!("ftp:///{name}"));
        assert_eq!(h2s["print"]["bed_leveling"], 1);
        assert_eq!(
            job_id(h2s["print"]["subtask_name"].as_str().unwrap()),
            Some(&name[..32])
        );
        assert!(project("01P000", "A1", name).is_err());
        assert!(project("094000", "H2D", name).is_err());
        assert!(project("000000", "A1", name).is_err());
        assert!(project("039000", "A1", &format!("PrintDock-{name}")).is_err());
        assert!(project("039000", "A1", &format!("{name}\r\nNOOP")).is_err());
    }

    #[test]
    fn reject_busy_error_wrong_nozzle_and_wrong_control_state() {
        let mut s = Live::default();
        s.merge(
            json!({"gcode_state":"IDLE","nozzle_diameter":"0.400"})
                .as_object()
                .unwrap(),
            false,
        );
        assert_eq!(s.fresh, 1);
        assert!(s.check_ready("0.4").is_ok());
        assert!(s.check_ready("0.6").is_err());
        assert!(!s.permits("stop"));
        s.report.insert("print_error".into(), json!(1));
        assert!(s.check_ready("0.4").is_err());
        s.merge(
            json!({"gcode_state":"RUNNING","print_error":0})
                .as_object()
                .unwrap(),
            false,
        );
        assert_eq!(s.fresh, 1);
        assert!(s.check_ready("0.4").is_err());
        assert!(s.permits("pause") && s.permits("stop") && !s.permits("resume"));
        s.merge(
            json!({"command":"push_status","gcode_state":"PAUSE"})
                .as_object()
                .unwrap(),
            true,
        );
        assert_eq!(s.fresh, 2);
        assert!(s.permits("resume") && s.permits("stop") && !s.permits("pause"));
    }

    #[test]
    fn cloud_and_signed_firmware_stay_read_only_across_deltas() {
        // No connection is polled, so no socket or network request is created.
        let (client, _connection) = Client::new(MqttOptions::new("offline", "localhost", 8883), 1);
        for flag in [
            json!({"fun":"20000000"}),
            json!({"flag3":"65536"}),
            json!({"flag3":"10000"}),
            json!({"flag3":8863}),
            json!({"flag3":65552}),
            json!({"fun":"","flag3":221848}),
            json!({"flag3":null}),
            json!({"fun":"invalid"}),
        ] {
            let mut s = Live {
                client: Some(client.clone()),
                ..Live::default()
            };
            assert!(s.authorized(true).is_err());
            s.merge(json!({"gcode_state":"IDLE"}).as_object().unwrap(), false);
            assert!(s.authorized(true).is_err());
            assert!(s.authorized(false).is_err());
            s.merge(flag.as_object().unwrap(), false);
            s.merge(json!({"mc_percent":20}).as_object().unwrap(), false);
            assert!(s.authorized(true).is_err());
        }
    }

    #[test]
    fn a1_developer_mode_follows_explicit_reports_and_survives_deltas() {
        let (client, _connection) = Client::new(MqttOptions::new("offline", "localhost", 8883), 1);
        let mut live = Live {
            client: Some(client),
            ..Live::default()
        };
        for (report, writable) in [
            (json!({"gcode_state":"FINISH", "flag3":221848}), false),
            (json!({"flag3":221832}), true),
            (json!({"nozzle_temper":25}), true),
            (json!({"fun":"", "flag3":90783}), false),
            (json!({"flag3":90767}), true),
            (json!({"flag3":8863}), false),
            (json!({"fun":"20000000", "flag3":65536}), false),
            (json!({"fun":"10000000", "flag3":65536}), true),
        ] {
            live.merge(report.as_object().unwrap(), false);
            assert_eq!(live.authorized(true).is_ok(), writable, "{report}");
            assert!(live.authorized(false).is_err());
        }
    }

    #[test]
    fn sqlite_keeps_delta_state_and_only_persists_public_fields() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute("INSERT INTO printers(id,serial,name,created_at,updated_at) VALUES('id','01P','test','x','x')",[])?;
        let mut s = Live::default();
        unavailable(&db, "id", "等待设备上报", "")?;
        s.merge(
            json!({"gcode_state":"RUNNING","layer_num":"17","nozzle_temper":210.0,
            "secret":"private","subtask_name":"test"})
            .as_object()
            .unwrap(),
            false,
        );
        s.merge(json!({"mc_percent":"45.5"}).as_object().unwrap(), false);
        s.persist(&db, "id", false)?;
        let (status,layer,progress,temp,control,payload): (String,u32,f64,f64,bool,String) =
            db.query_row("SELECT state,current_layer,progress,nozzle_temp,firmware_control,payload_json FROM printers",
            [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)))?;
        assert_eq!(status, "running");
        assert_eq!((layer, progress, temp, control), (17, 45.5, 210.0, false));
        assert!(!payload.contains("private"));
        assert!(payload.contains("test"));
        Ok(())
    }
}
