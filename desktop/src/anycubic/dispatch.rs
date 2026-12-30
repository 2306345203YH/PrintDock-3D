//! Kobra X LAN upload and one-shot start. Protocol references:
//! github.com/bloodf/kobracontrol (docs/protocol.md and src/kobracontrol/kobra.py)
//! github.com/NatHacks/Kobralink (docs/protocol.md, slot and feed status codes).
use super::{client, info, list, session};
use crate::{Shared, library, three_mf::Filament};
use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::{Body, Client as HttpClient};
use rumqttc::{Client, Connection, Event, Incoming, QoS, RecvTimeoutError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fmt,
    fs::File,
    io::{Cursor, Read},
    net::Ipv4Addr,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Selection {
    pub id: usize,
    pub index: usize,
    pub color: String,
}

#[derive(Debug)]
pub struct StartUnknown;
impl fmt::Display for StartUnknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Kobra X 未能确认启动结果，请在机身核实任务，切勿重复发送。")
    }
}
impl std::error::Error for StartUnknown {}

fn bound(s: &Shared, id: &str) -> Result<Ipv4Addr> {
    let host: String = s.db()?.query_row(
        "SELECT host FROM printers WHERE id=? AND adapter='anycubic' AND model='Anycubic Kobra X'
         AND online=1 AND mqtt_connected=1 AND state='idle' AND host<>''",
        [id],
        |r|r.get(0),
    ).context("Kobra X 未确认在线空闲")?;
    Ok(host.parse()?)
}

fn claimed(s: &Shared, id: &str, host: Ipv4Addr, job: &str) -> Result<()> {
    ensure!(bound(s, id)? == host, "Kobra X 地址已变化，请重新确认设备");
    let ok: bool = s.db()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM library WHERE kind='jobs' AND id=?1
         AND json_extract(record,'$.status')='发送中' AND json_extract(record,'$.printer_id')=?2
         AND json_extract(record,'$.machine')='Anycubic Kobra X')",
        (job, id),
        |r| r.get(0),
    )?;
    ensure!(ok, "Kobra X 任务状态已变更，已中止发送");
    Ok(())
}

fn channels(data: &Value) -> Result<Vec<Value>> {
    let boxes = data["multi_color_box"]
        .as_array()
        .context("Kobra X 未报告料架状态")?;
    // Only the verified, built-in four-way feeder. Attaching an ACE changes
    // the printer's routing and the meaning of the fourth inlet.
    ensure!(
        data["head_tools_model"] == 1
            && boxes.len() == 1
            && boxes[0]["id"] == -1
            && boxes[0]["model_id"] == 40002,
        "当前 Kobra X 直发仅支持机身四路料架，请核对外接料架状态"
    );
    let holder = &boxes[0];
    ensure!(
        holder["status"] == 1
            && holder["feed_status"]["code"] == 200
            && matches!(
                holder["feed_status"]["current_status"].as_i64(),
                Some(-1 | 10 | 11)
            ),
        "Kobra X 正在进退料或料架未就绪"
    );
    let slots = holder["slots"].as_array().context("Kobra X 未报告料槽")?;
    let mut seen = HashSet::new();
    let mut available = Vec::new();
    for slot in slots {
        let index = slot["index"]
            .as_u64()
            .filter(|&n| n < 4)
            .context("Kobra X 料槽编号异常")?;
        ensure!(seen.insert(index), "Kobra X 报告了重复的料槽编号");
        if slot["status"] != 5 || !matches!(slot["edit_status"].as_u64(), Some(0 | 1)) {
            continue;
        }
        let Some(kind) = slot["type"].as_str().filter(|v| {
            !v.is_empty()
                && v.len() <= 24
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+ -_".contains(&b))
        }) else {
            continue;
        };
        let Ok([r, g, b]) = serde_json::from_value::<[u8; 3]>(slot["color"].clone()) else {
            continue;
        };
        available.push(json!({"index":index,"label":format!("机身料槽 {}",index+1),
            "material":kind,"color":format!("#{r:02X}{g:02X}{b:02X}")}));
    }
    ensure!(
        !available.is_empty(),
        "Kobra X 没有已装料且可用的通道，请在机身核对耗材"
    );
    Ok(available)
}

fn rgba(color: &str) -> Result<[u8; 4]> {
    ensure!(
        color.len() == 7
            && color.starts_with('#')
            && color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
        "Kobra X 耗材颜色无效"
    );
    let channel = |i| u8::from_str_radix(&color[i..i + 2], 16);
    Ok([channel(1)?, channel(3)?, channel(5)?, 255])
}

fn mapping(tools: &[Filament], selected: &[Selection], available: &[Value]) -> Result<Vec<Value>> {
    ensure!(
        (1..=4).contains(&tools.len()) && selected.len() == tools.len(),
        "每种切片耗材都需要选择一个 Kobra X 料槽"
    );
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for (i, tool) in tools.iter().enumerate() {
        let slot = selected
            .iter()
            .find(|s| s.id == i + 1)
            .context("Kobra X 耗材顺序不完整")?;
        ensure!(
            slot.index < 4 && seen.insert(slot.index),
            "请为不同耗材选择不同的 Kobra X 机身料槽"
        );
        let actual = available
            .iter()
            .find(|p| p["index"] == slot.index)
            .context("选定的 Kobra X 料槽已不可用")?;
        ensure!(
            actual["material"] == tool.material && actual["color"] == slot.color,
            "Kobra X 料槽 {} 的耗材或颜色已变更，请重新选择",
            slot.index + 1
        );
        let paint = rgba(&tool.color)?;
        let spool = rgba(&slot.color)?;
        result.push(
            json!({"paint_index":i,"ams_index":slot.index,"paint_color":paint,
            "ams_color":spool,"material_type":tool.material}),
        );
    }
    Ok(result)
}

pub fn validate(tools: &[Filament], selected: &[Selection], available: &[Value]) -> Result<()> {
    mapping(tools, selected, available)?;
    Ok(())
}

fn check_info(host: Ipv4Addr, data: &Value) -> Result<()> {
    ensure!(
        data["model"] == "Anycubic Kobra X" && data["ip"] == host.to_string(),
        "Kobra X 局域网设备身份发生变化"
    );
    ensure!(
        data["state"] == "free" && data.get("project") == Some(&Value::Null),
        "Kobra X 当前有任务或设备未就绪"
    );
    // Firmware 1.1.5.8 omits nozzle diameter. The confirmation dialog must
    // ask the operator to verify the fitted 0.4 mm nozzle.
    if let Some(size) = data.get("nozzle_diameter") {
        ensure!(
            size == "0.4" || size == 0.4,
            "Kobra X 未确认安装 0.4 mm 喷嘴"
        );
    }
    Ok(())
}

fn upload_url(host: Ipv4Addr, data: &Value) -> Result<String> {
    let prefix = format!("http://{host}:18910/gcode_upload?s=");
    let token = data["urls"]["fileUploadurl"]
        .as_str()
        .and_then(|url| url.strip_prefix(&prefix))
        .filter(|s| {
            (6..=512).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .context("Kobra X 未提供本机有效的上传地址")?;
    Ok(format!("{prefix}{token}"))
}

fn receipt(data: &Value, name: &str) -> Result<()> {
    ensure!(
        data["code"] == 200 && data["data"]["gcode"] == name,
        "Kobra X 未确认收到本次文件，未启动打印"
    );
    Ok(())
}

fn upload(url: String, name: &str, file: File, size: u64) -> Result<()> {
    // KobraControl and Kobralink use this short multipart delimiter, a
    // separate filename field and two different byte counts. Stream the file.
    const BOUNDARY: &str = "------------------------a3a050b927d92a4c";
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            && (1..=512 * 1024 * 1024).contains(&size)
            && file.metadata()?.len() == size,
        "KX 文件名或长度无效，未启动打印"
    );
    let head = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"filename\"\r\n\r\n{name}\r\n\
        --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"gcode\"; filename=\"{name}\"\r\n\
        Content-Type: application/octet-stream\r\n\r\n"
    );
    let tail = format!("\r\n--{BOUNDARY}--\r\n");
    let length = size + (head.len() + tail.len()) as u64;
    let body = Cursor::new(head)
        .chain(file.take(size))
        .chain(Cursor::new(tail));
    let client = HttpClient::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .http1_title_case_headers()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()?;
    let start = Instant::now();
    let response = client
        .post(url)
        .header("X-File-Length", size.to_string())
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header("Connection", "close")
        .body(Body::sized(body, length))
        .send()
        .map_err(|err| {
            let reason = if err.is_timeout() {
                "等待超时"
            } else if err.is_connect() {
                "连接打印机失败"
            } else if err.is_body() {
                "发送文件时连接中断"
            } else {
                "连接中断或响应头无效"
            };
            // Never put the signed upload URL in the task history.
            anyhow::anyhow!(
                "Kobra X 上传未确认（{reason}，耗时 {:.1} 秒），未启动打印",
                start.elapsed().as_secs_f32()
            )
        })?;
    ensure!(
        response.status() == 200,
        "Kobra X 拒绝接收文件（HTTP {}），未启动打印",
        response.status().as_u16()
    );
    let body: Value = serde_json::from_reader(response.take(16384))
        .map_err(|_| anyhow::anyhow!("Kobra X 上传回执无效，未启动打印"))?;
    receipt(&body, name)
}

fn start_data(name: &str, size: u64, mapping: Vec<Value>, info: &Value) -> Value {
    // The file is already in local storage. KX expects a folder, followed by
    // a separate filename. A full filename in filepath leads to error 10111.
    json!({
        "taskid":"-1","filename":name,"filepath":"/","filetype":1,"project_type":1,
        "filesize":size,"url":"","md5":"",
        "ams_settings":{"use_ams":true,"ams_box_mapping":mapping},
        "task_settings":{
            "auto_leveling":u8::from(info["features"]["auto_leveling_support"]==true),
            "flow_calibration":0,"vibration_compensation":0,"dry_mode":0,
            "ai_settings":{"status":0,"count":0,"type":1},
            "timelapse":{"status":0,"count":0,"type":64},
            "drying_settings":{"status":0,"target_temp":0,"duration":0,"remain_time":0},
            "model_objects_skip_parts":[]
        }
    })
}

struct Lane {
    mqtt: Client,
    conn: Connection,
    key: String,
    prefix: String,
    host: Ipv4Addr,
}

impl Lane {
    fn connect(host: Ipv4Addr, id: &str) -> Result<Self> {
        let http = client()?;
        let device = info(&http, host)?;
        ensure!(device.id() == id, "Kobra X 与绑定设备不匹配");
        let (opts, key) = session::mqtt(&http, &device).context("Kobra X 发送会话授权失败")?;
        let (mqtt, mut conn) = Client::new(opts, 12);
        let event = conn
            .recv_timeout(Duration::from_secs(6))
            .map_err(|_| anyhow::anyhow!("连接 Kobra X 超时"))?
            .context("Kobra X 未接受局域网会话")?;
        ensure!(
            matches!(event, Event::Incoming(Incoming::ConnAck(_))),
            "Kobra X 未确认登录"
        );
        let prefix = format!("anycubic/anycubicCloud/v1/printer/public/{key}/");
        for topic in [
            "response",
            "info/report",
            "multiColorBox/report",
            "print/report",
        ] {
            mqtt.try_subscribe(format!("{prefix}{topic}"), QoS::AtMostOnce)
                .context("Kobra X 订阅失败")?;
        }
        Ok(Self {
            mqtt,
            conn,
            key,
            prefix,
            host,
        })
    }

    fn publish(&self, kind: &str, action: &str, data: Value) -> Result<String> {
        let msgid = Uuid::new_v4().to_string();
        let body = json!({"type":kind,"action":action,"data":data,"msgid":msgid,"timestamp":chrono::Utc::now().timestamp_millis()});
        self.mqtt
            .try_publish(
                format!(
                    "anycubic/anycubicCloud/v1/slicer/printer/{}/{kind}",
                    self.key
                ),
                QoS::AtMostOnce,
                false,
                body.to_string(),
            )
            .context("无法提交 Kobra X 请求")?;
        Ok(msgid)
    }

    fn next(&mut self, until: Instant) -> Result<Option<(String, Value)>> {
        while Instant::now() < until {
            let event = match self
                .conn
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => bail!("Kobra X 已断开"),
                Ok(result) => result.context("Kobra X 连接中断")?,
            };
            let Event::Incoming(Incoming::Publish(packet)) = event else {
                continue;
            };
            if packet.retain {
                continue;
            }
            let Some(topic) = packet.topic.strip_prefix(&self.prefix) else {
                continue;
            };
            let msg = serde_json::from_slice(&packet.payload).context("Kobra X 应答无效")?;
            return Ok(Some((topic.into(), msg)));
        }
        Ok(None)
    }

    fn read(&mut self, kind: &str, action: &str, reply: &str) -> Result<Value> {
        let msgid = self.publish(kind, action, Value::Null)?;
        let until = Instant::now() + Duration::from_secs(5);
        let mut ack = false;
        let report = format!("{kind}/report");
        while let Some((topic, mut msg)) = self.next(until)? {
            if topic == "response" && msg["msgid"] == msgid {
                ensure!(msg["code"] == 0, "Kobra X 拒绝状态查询");
                ack = true;
            } else if ack && topic == report && msg["type"] == kind && msg["action"] == reply {
                ensure!(
                    msg["code"] == 200 && matches!(msg["state"].as_str(), Some("done" | "success")),
                    "Kobra X 未确认状态查询"
                );
                return Ok(msg["data"].take());
            }
        }
        bail!("Kobra X 状态查询超时")
    }

    fn status(&mut self) -> Result<Value> {
        let d = self.read("info", "query", "report")?;
        check_info(self.host, &d)?;
        Ok(d)
    }

    fn slots(&mut self) -> Result<Vec<Value>> {
        channels(&self.read("multiColorBox", "getInfo", "getInfo")?)
    }

    fn start(mut self, name: &str, payload: Value) -> Result<String> {
        let msgid = self.publish("print", "start", payload)?;
        let mut watch = Started::default();
        let deadline = Instant::now() + Duration::from_secs(16);
        let mut poll = Instant::now() + Duration::from_secs(1);
        loop {
            let now = Instant::now();
            if watch.confirmed(now) {
                return Ok("Kobra X 已发送启动请求，等待实机状态。".into());
            }
            if now >= deadline {
                return Err(StartUnknown.into());
            }
            if now >= poll {
                self.publish("info", "query", Value::Null)
                    .map_err(|_| StartUnknown)?;
                poll = now + Duration::from_secs(2);
            }
            if let Some((topic, msg)) = self.next(poll.min(deadline)).map_err(|_| StartUnknown)? {
                watch.observe(&topic, &msg, &msgid, name)?;
            }
        }
    }
}

// The acknowledgement is delivery only. Require an exact task filename, then
// watch for immediate stop reports before treating the start as accepted.
#[derive(Default)]
struct Started {
    ack: bool,
    matched: Option<Instant>,
}
impl Started {
    fn confirmed(&self, now: Instant) -> bool {
        self.matched
            .is_some_and(|at| now.duration_since(at) >= Duration::from_secs(5))
    }
    fn observe(&mut self, topic: &str, r: &Value, msgid: &str, name: &str) -> Result<()> {
        if topic == "response" && r["msgid"] == msgid {
            if r["code"].as_i64().is_some_and(|code| code != 0) {
                bail!("Kobra X 已拒绝启动请求")
            }
            self.ack = r["code"] == 0;
        }
        if !self.ack {
            return Ok(());
        }
        let matches = |p: &Value| {
            p["filename"]
                .as_str()
                .is_some_and(|f| f == name || f.strip_prefix('/') == Some(name))
        };
        if topic == "info/report" && r["action"] == "report" && r["code"] == 200 {
            let info = &r["data"];
            if info["state"] == "busy" && matches(&info["project"]) {
                self.matched.get_or_insert_with(Instant::now);
            } else if self.matched.is_some() && info["state"] == "free" {
                return Err(StartUnknown.into());
            }
        }
        if topic == "print/report" && matches!(r["action"].as_str(), Some("start" | "stop")) {
            let this_job = matches(&r["data"]);
            let failed = matches!(r["state"].as_str(), Some("failed" | "stoped" | "stopped"))
                || r["code"].as_i64().is_some_and(|v| !matches!(v, 0 | 200));
            if failed {
                if this_job || r["msgid"] == msgid {
                    bail!("Kobra X 报告启动失败，请检查机内文件及料槽");
                }
                if self.matched.is_some() {
                    return Err(StartUnknown.into());
                }
            } else if this_job && r["action"] == "start" && (r["code"] == 0 || r["code"] == 200) {
                self.matched.get_or_insert_with(Instant::now);
            }
        }
        Ok(())
    }
}

pub fn ready(s: &Shared, id: &str) -> Result<Vec<Value>> {
    ensure!(!library::pending(&s.db()?, id)?, "Kobra X 有待确认任务");
    let host = bound(s, id)?;
    let mut lane = Lane::connect(host, id)?;
    let available = lane.slots()?;
    let status = lane.status()?;
    upload_url(host, &status)?;
    Ok(available)
}

fn stored(inventory: &[crate::printer::storage::Entry], name: &str, size: u64) -> Result<()> {
    let mut same = inventory
        .iter()
        .filter(|entry| entry.path.eq_ignore_ascii_case(name));
    ensure!(
        same.next()
            .is_some_and(|entry| entry.path == name && entry.size == size)
            && same.next().is_none(),
        "Kobra X 上传后文件名或大小核对失败，未启动打印"
    );
    Ok(())
}

pub fn send(
    s: &Shared,
    id: &str,
    path: &Path,
    job: &str,
    tools: &[Filament],
    slots: &[Selection],
) -> Result<String> {
    ensure!(
        Uuid::parse_str(job).is_ok_and(|u| u.simple().to_string() == job),
        "Kobra X 任务编号无效"
    );
    let name = format!("PrintDock-{job}.gcode");
    let host = bound(s, id)?;
    claimed(s, id, host, job)?;
    let file = File::options().read(true).share_mode(1).open(path)?;
    let stat = file.metadata()?;
    let size = stat.len();
    ensure!(
        stat.is_file()
            && path.extension().is_some_and(|ext| ext == "gcode")
            && (1..=512 * 1024 * 1024).contains(&size),
        "Kobra X 切片文件无效"
    );
    ensure!(
        !list(s, id)?
            .iter()
            .any(|f| f.path.eq_ignore_ascii_case(&name)),
        "Kobra X 已存在同名文件，未覆盖或启动任务"
    );
    {
        let mut lane = Lane::connect(host, id)?;
        validate(tools, slots, &lane.slots()?)?;
        let url = upload_url(host, &lane.status()?)?;
        claimed(s, id, host, job)?;
        upload(url, &name, file, size)?;
    }
    // The firmware exposes no G-code download. Require matching receipt,
    // inventory filename and exact size, then renew the session after transfer.
    stored(&list(s, id)?, &name, size)?;
    let mut lane = Lane::connect(host, id)?;
    let assignments = mapping(tools, slots, &lane.slots()?)?;
    let status = lane.status()?;
    claimed(s, id, host, job)?;
    lane.start(&name, start_data(&name, size, assignments, &status))
}
