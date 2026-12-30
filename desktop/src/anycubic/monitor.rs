mod jobs;

use super::{Entry, Request, client, info, session};
use crate::{AppState, Shared, now};
use anyhow::{Context, Result, bail, ensure};
use rumqttc::{Client, Event, Incoming, QoS, RecvTimeoutError};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    net::Ipv4Addr,
    sync::{Weak, mpsc},
    time::{Duration, Instant},
};
use uuid::Uuid;

fn state(data: &Value) -> Result<&'static str> {
    let project = &data["project"];
    Ok(match data["state"].as_str() {
        Some("free") => "idle",
        // KX 1.1.5.8 reports print_status=1 during extrusion, without a string state.
        Some("busy")
            if project.get("state").is_none()
                && project["print_status"] == 1
                && project["pause"] == 0
                && project["curr_layer"]
                    .as_u64()
                    .zip(project["total_layers"].as_u64())
                    .is_some_and(|(n, total)| n > 0 && n <= total) =>
        {
            "running"
        }
        Some("busy") => jobs::phase(project).unwrap_or("设备忙"),
        _ => bail!("Kobra X 未报告工作状态"),
    })
}

fn record(s: &Shared, id: &str, d: &Value, jobs: &mut jobs::Tracker) -> Result<()> {
    let p = &d["project"];
    let t = &d["temp"];
    let version = d["version"].as_str().context("Kobra X 未返回固件版本")?;
    ensure!(
        version.len() <= 48
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Kobra X 固件版本无效"
    );
    let phase = jobs.info(s, id, d, state(d)?)?;
    s.beds.observe(id, phase, true);
    let progress = p["progress"].as_f64().filter(|n| (0.0..=100.0).contains(n));
    let current = p["curr_layer"].as_u64();
    let total = p["total_layers"].as_u64();
    let job = p["filename"].as_str().and_then(jobs::key).filter(|_| {
        matches!(phase, "running" | "paused")
            && current.zip(total).is_some_and(|(n, t)| n > 0 && n <= t)
    });
    s.db()?.execute("UPDATE printers SET online=1,mqtt_connected=1,firmware_control=0,connection_error='',state=?2,firmware=?3,
        nozzle_temp=?4,nozzle_target=?5,bed_temp=?6,bed_target=?7,
        progress=CASE WHEN ?2 IN ('idle','prepare') THEN 0 ELSE coalesce(?8,progress) END,
        current_layer=CASE WHEN ?2 IN ('idle','prepare') THEN 0 ELSE coalesce(?9,current_layer) END,
        total_layers=CASE WHEN ?2 IN ('idle','prepare') THEN 0 ELSE coalesce(?10,total_layers) END,
        last_seen=?11,updated_at=?11,payload_json=?12 WHERE id=?1 AND adapter='anycubic'",params![
            id,phase,version,t["curr_nozzle_temp"].as_f64(),t["target_nozzle_temp"].as_f64(),
            t["curr_hotbed_temp"].as_f64(),t["target_hotbed_temp"].as_f64(),progress,current,total,now(),
            json!({"kx_job":job}).to_string()
        ])?;
    Ok(())
}

fn camera(host: Ipv4Addr, data: &Value) -> Option<String> {
    let url = data["urls"]["rtspUrl"].as_str()?;
    let token = url.strip_prefix(&format!("http://{host}:18088/live/"))?;
    ((4..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
    .then(|| url.to_owned())
}

fn entries(records: &[Value]) -> Result<Vec<Entry>> {
    let mut result = Vec::new();
    for f in records {
        if f["is_dir"] == true {
            continue;
        }
        let name = f["filename"]
            .as_str()
            .context("Kobra X 存储记录缺少文件名")?;
        if !super::safe_file(name) {
            continue;
        }
        // A printer without a synchronized clock sometimes reports an uptime instead of an epoch.
        let modified = f["timestamp"].as_i64().and_then(|n| match n {
            946684800..=4102444799 => Some(n),
            946684800000..=4102444799999 => Some(n / 1000),
            _ => None,
        });
        result.push(Entry {
            path: name.to_owned(),
            size: f["size"].as_u64().context("Kobra X 存储记录缺少文件大小")?,
            modified,
        });
    }
    Ok(result)
}

pub(super) fn query(
    mqtt: &Client,
    key: &str,
    kind: &str,
    action: &str,
    data: Value,
) -> Result<String> {
    let topic = format!("anycubic/anycubicCloud/v1/web/printer/{key}/{kind}");
    let msgid = Uuid::new_v4().to_string();
    let payload = json!({"type":kind,"action":action,"data":data,
        "timestamp":chrono::Utc::now().timestamp_millis(),"msgid":msgid});
    mqtt.try_publish(topic, QoS::AtMostOnce, false, payload.to_string())
        .context("Kobra X 未能发送请求")?;
    Ok(msgid)
}

struct Listing {
    tx: mpsc::Sender<Result<Vec<Entry>>>,
    start: Instant,
    page: u32,
    files: Vec<Entry>,
}

impl Listing {
    fn next(&mut self, mqtt: &Client, key: &str) -> Result<()> {
        self.page += 1;
        query(
            mqtt,
            key,
            "file",
            "listLocal",
            json!({"path":"/","page_num":self.page,"page_size":200}),
        )?;
        Ok(())
    }
    fn receive(&mut self, msg: &Value) -> Result<bool> {
        ensure!(msg["code"] == 200, "Kobra X 拒绝读取机内存储");
        let records = msg["data"]["records"]
            .as_array()
            .context("Kobra X 未返回文件列表")?;
        let page = entries(records)?;
        ensure!(
            self.page <= 20 && !page.iter().any(|e| self.files.contains(e)),
            "Kobra X 文件列表分页异常"
        );
        self.files.extend(page);
        Ok(records.len() < 200)
    }
}

// KX LAN MQTT queries follow bloodf/kobracontrol docs/protocol.md. Only accept
// reports for the bound device. Store selected fields, never the signed URLs.
pub(super) fn run(
    weak: &Weak<AppState>,
    id: &str,
    host: Ipv4Addr,
    rx: &mpsc::Receiver<Request>,
) -> Result<()> {
    let http = client()?;
    let device = info(&http, host)?;
    ensure!(device.id() == id, "Kobra X 地址已变更，请重新发现设备");
    let (opts, key) = session::mqtt(&http, &device)
        .context("无法建立 Kobra X 局域网授权，请核对设备的局域网模式")?;
    let (mqtt, mut conn) = Client::new(opts, 16);
    let event = conn
        .recv_timeout(Duration::from_secs(6))
        .map_err(|_| anyhow::anyhow!("Kobra X 登录超时"))?
        .context("Kobra X 证书或登录验证失败")?;
    ensure!(
        matches!(event, Event::Incoming(Incoming::ConnAck(_))),
        "Kobra X 未确认登录"
    );
    let prefix = format!("anycubic/anycubicCloud/v1/printer/public/{key}/");
    for kind in ["info", "file", "print"] {
        mqtt.try_subscribe(format!("{prefix}{kind}/report"), QoS::AtMostOnce)
            .context("无法订阅 Kobra X 状态")?;
    }
    let mut last = Instant::now();
    let mut next = last;
    let mut url: Option<String> = None;
    let mut pending: Option<Listing> = None;
    let mut details = Vec::<(String, Instant, mpsc::Sender<Result<Value>>)>::new();
    let mut jobs = jobs::Tracker::default();
    loop {
        ensure!(
            last.elapsed() < Duration::from_secs(19),
            "Kobra X 长时间未返回状态"
        );
        if Instant::now() >= next {
            query(&mqtt, &key, "info", "query", Value::Null)?;
            next = Instant::now() + Duration::from_secs(4);
        }
        if pending
            .as_ref()
            .is_some_and(|p| p.start.elapsed() > Duration::from_secs(6))
            && let Some(p) = pending.take()
        {
            let _ = p.tx.send(Err(anyhow::anyhow!("Kobra X 读取文件列表超时")));
        }
        details.retain(|(_, t, _)| t.elapsed() < Duration::from_secs(6));
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) => (),
            Ok(Request::Camera(tx)) => {
                let _ = tx.send(url.clone().context("Kobra X 未提供相机视频流"));
            }
            Ok(Request::List(tx)) if pending.is_some() => {
                let _ = tx.send(Err(anyhow::anyhow!("正在读取 Kobra X 文件列表")));
            }
            Ok(Request::List(tx)) => {
                let mut listing = Listing {
                    tx,
                    start: Instant::now(),
                    page: 0,
                    files: Vec::new(),
                };
                listing.next(&mqtt, &key)?;
                pending = Some(listing);
            }
            Ok(Request::Details(name, tx)) => {
                if details.len() >= 8 {
                    let _ = tx.send(Err(anyhow::anyhow!("请稍后再查询 Kobra X 文件详情")));
                } else {
                    query(
                        &mqtt,
                        &key,
                        "file",
                        "fileDetails",
                        json!({"root":"local","filename":name}),
                    )?;
                    details.push((name, Instant::now(), tx));
                }
            }
        }
        let event = match conn.recv_timeout(Duration::from_millis(250)) {
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => bail!("Kobra X MQTT 已断开"),
            Ok(event) => event.context("Kobra X 局域网连接中断")?,
        };
        let Event::Incoming(Incoming::Publish(packet)) = event else {
            continue;
        };
        if packet.retain {
            continue;
        }
        let Some(topic) = packet.topic.strip_prefix(&prefix) else {
            continue;
        };
        let msg: Value = serde_json::from_slice(&packet.payload).context("Kobra X 消息格式无效")?;
        if topic == "info/report" && msg["action"] == "report" && msg["code"] == 200 {
            let Some(s) = weak.upgrade() else {
                return Ok(());
            };
            url = camera(host, &msg["data"]);
            record(&s, id, &msg["data"], &mut jobs)?;
            last = Instant::now();
        } else if topic == "print/report" {
            let Some(s) = weak.upgrade() else {
                return Ok(());
            };
            jobs.event(&s, id, &msg)?;
        } else if topic == "file/report"
            && msg["action"] == "fileDetails"
            && msg["data"]["root"] == "local"
            && let Some(i) = details
                .iter()
                .position(|(name, _, _)| msg["data"]["filename"] == *name)
        {
            let (_, _, tx) = details.swap_remove(i);
            let result = if msg["code"] == 200 && msg["data"]["file_details"].is_object() {
                Ok(msg["data"]["file_details"].clone())
            } else {
                Err(anyhow::anyhow!("Kobra X 未提供此文件的切片详情"))
            };
            let _ = tx.send(result);
        } else if topic == "file/report"
            && msg["action"] == "listLocal"
            && let Some(mut p) = pending.take()
        {
            match p.receive(&msg) {
                Ok(true) => {
                    let _ = p.tx.send(Ok(p.files));
                }
                Ok(false) => {
                    p.next(&mqtt, &key)?;
                    pending = Some(p);
                }
                Err(e) => {
                    let _ = p.tx.send(Err(e));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_busy_from_printing() {
        assert_eq!(
            state(&json!({"state":"free","project":null})).unwrap(),
            "idle"
        );
        assert_eq!(
            state(&json!({"state":"busy","project":null})).unwrap(),
            "设备忙"
        );
        assert_eq!(
            state(&json!({"state":"busy","project":{"state":"printing"}})).unwrap(),
            "running"
        );
        assert_eq!(
            state(&json!({"state":"busy","project":{"state":"printing","pause":1}})).unwrap(),
            "paused"
        );
    }

    #[test]
    fn accepts_only_the_printers_own_live_stream() {
        let host = "192.168.1.91".parse().unwrap();
        for (link, ok) in [
            ("http://192.168.1.91:18088/live/abcD234", true),
            ("http://192.168.1.92:18088/live/abcD234", false),
            ("http://192.168.1.91:18088/live/..%2fother", false),
            ("http://192.168.1.91:18088/live/abcD234?url=test", false),
        ] {
            assert_eq!(
                camera(host, &json!({"urls":{"rtspUrl":link}})).is_some(),
                ok
            );
        }
    }

    #[test]
    fn local_storage_filters_and_validates_records() {
        let files = entries(&[
            json!({"filename":"sample.gcode","size":124,"timestamp":1234123}),
            json!({"filename":"x.3mf","size":235,"timestamp":1732123456000i64}),
            json!({"filename":"../unsafe.gcode","size":3}),
            json!({"filename":"folder.gcode","is_dir":true}),
        ])
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].modified, None);
        assert_eq!(files[1].modified, Some(1732123456));
        assert!(entries(&[json!({"filename":"bad.gcode"})]).is_err());
    }
}
