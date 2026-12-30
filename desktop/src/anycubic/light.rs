use super::{client, info, monitor, session};
use crate::{Shared, library};
use anyhow::{Context, Result, bail, ensure};
use rumqttc::{Client, Connection, Event, Incoming, QoS};
use serde_json::{Value, json};
use std::{
    net::Ipv4Addr,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Operation {
    Activity,
    Read,
    Set(bool),
}

fn idle_host(s: &Shared, id: &str) -> Result<Ipv4Addr> {
    let db = s.db()?;
    let host:String=db.query_row(
        "SELECT host FROM printers WHERE id=? AND adapter='anycubic' AND model='Anycubic Kobra X'
         AND online=1 AND mqtt_connected=1 AND state='idle' AND host<>''",[id],|r|r.get(0)
    ).context("Kobra X 未确认在线空闲，无法临时补光")?;
    ensure!(
        !library::pending(&db, id)?,
        "Kobra X 有待确认任务，无法临时补光"
    );
    Ok(host.parse()?)
}

fn is_on(data: &Value) -> Result<bool> {
    let lights = data["lights"]
        .as_array()
        .context("Kobra X 未报告灯状态，无法补光")?;
    let mut camera = lights.iter().filter(|light| light["type"] == 3);
    let lamp = camera.next().context("Kobra X 未提供可查询的摄像灯")?;
    ensure!(camera.next().is_none(), "Kobra X 摄像灯状态不唯一");
    match (lamp["status"].as_u64(), lamp["brightness"].as_u64()) {
        (Some(0), Some(0)) => Ok(false),
        (Some(1), Some(1..=100)) => Ok(true),
        _ => bail!("Kobra X 摄像灯状态不明确，未确认开关和亮度"),
    }
}

// Use a separate, short-lived subscription. The camera callback uses the
// monitor connection, which must keep serving previews and status reports.
struct Lamp {
    mqtt: Client,
    connection: Connection,
    key: String,
    prefix: String,
}

impl Lamp {
    fn connect(host: Ipv4Addr, id: &str) -> Result<Self> {
        let http = client()?;
        let device = info(&http, host)?;
        ensure!(device.id() == id, "Kobra X 设备身份已变更");
        let (options, key) = session::mqtt(&http, &device).context("Kobra X 补光会话授权失败")?;
        let (mqtt, mut connection) = Client::new(options, 8);
        let event = connection
            .recv_timeout(Duration::from_secs(6))
            .map_err(|_| anyhow::anyhow!("Kobra X 补光会话连接超时"))?
            .context("Kobra X 补光会话连接失败")?;
        ensure!(
            matches!(event, Event::Incoming(Incoming::ConnAck(_))),
            "Kobra X 未确认补光会话"
        );
        let prefix = format!("anycubic/anycubicCloud/v1/printer/public/{key}/");
        for suffix in ["response", "info/report", "light/report"] {
            mqtt.try_subscribe(format!("{prefix}{suffix}"), QoS::AtMostOnce)
                .context("无法订阅 Kobra X 灯状态")?;
        }
        Ok(Self {
            mqtt,
            connection,
            key,
            prefix,
        })
    }

    // The printer acknowledges the request ID on /response, then assigns
    // its own ID on /report. An acknowledgement alone never proves lamp state.
    fn exchange(&mut self, op: Operation) -> Result<Value> {
        let (kind, action, data) = match op {
            Operation::Activity => ("info", "query", Value::Null),
            Operation::Read => ("light", "query", Value::Null),
            Operation::Set(on) => (
                "light",
                "control",
                json!({"type":3,"status":u8::from(on),"brightness":if on {100} else {0}}),
            ),
        };
        let msgid = monitor::query(&self.mqtt, &self.key, kind, action, data)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let report = format!("{kind}/report");
        let reply = if op == Operation::Activity {
            "report"
        } else {
            action
        };
        let mut acknowledged = false;
        while Instant::now() < deadline {
            let event = self
                .connection
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| anyhow::anyhow!("Kobra X 摄像灯应答超时"))?
                .context("Kobra X 补光会话中断")?;
            let Event::Incoming(Incoming::Publish(packet)) = event else {
                continue;
            };
            if packet.retain {
                continue;
            }
            let Some(suffix) = packet.topic.strip_prefix(&self.prefix) else {
                continue;
            };
            let mut msg: Value =
                serde_json::from_slice(&packet.payload).context("Kobra X 补光应答不完整")?;
            if suffix == "response" && msg["msgid"] == msgid {
                ensure!(msg["code"] == 0, "Kobra X 拒绝补光请求");
                acknowledged = true;
            } else if acknowledged
                && suffix == report
                && msg["type"] == kind
                && msg["action"] == reply
            {
                ensure!(
                    msg["code"] == 200 && matches!(msg["state"].as_str(), Some("done" | "success")),
                    "Kobra X 未确认补光请求"
                );
                return Ok(msg["data"].take());
            }
        }
        bail!("Kobra X 摄像灯应答超时")
    }
}

fn set_and_check(call: &mut impl FnMut(Operation) -> Result<Value>, on: bool) -> Result<()> {
    let command = call(Operation::Set(on));
    let observed = call(Operation::Read);
    command?;
    ensure!(is_on(&observed?)? == on, "Kobra X 摄像灯回读与请求不一致");
    Ok(())
}

fn illuminated(
    mut call: impl FnMut(Operation) -> Result<Value>,
    ready: impl Fn() -> Result<()>,
    capture: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    ensure!(
        call(Operation::Activity)?["state"] == "free",
        "Kobra X 未空闲，无法临时补光"
    );
    ensure!(
        !is_on(&call(Operation::Read)?)?,
        "Kobra X 摄像灯已开启，未改动原有灯光"
    );
    ready()?;
    // A lost confirmation can follow a successful switch. Always attempt to
    // restore the original, explicitly observed off state before returning.
    let frame = set_and_check(&mut call, true).and_then(|()| {
        thread::sleep(Duration::from_millis(800));
        ensure!(
            call(Operation::Activity)?["state"] == "free",
            "Kobra X 状态已变化，取消补光取图"
        );
        ready()?;
        capture()
    });
    set_and_check(&mut call, false).context("未确认 Kobra X 摄像灯恢复关闭，请在设备上检查")?;
    frame
}

pub fn with_light(
    s: &Shared,
    id: &str,
    capture: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let _guard =
        s.kx.1
            .try_lock()
            .map_err(|_| anyhow::anyhow!("已有 Kobra X 在临时补光"))?;
    let host = idle_host(s, id)?;
    let mut lamp = Lamp::connect(host, id)?;
    illuminated(
        |op| lamp.exchange(op),
        || {
            ensure!(idle_host(s, id)? == host, "Kobra X 连接地址已变更");
            Ok(())
        },
        capture,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn light(status: u8, brightness: u8) -> Value {
        json!({"lights":[{"type":3,"status":status,"brightness":brightness}]})
    }

    #[test]
    fn preexisting_or_unknown_light_is_never_changed() {
        for data in [
            light(1, 45),
            light(0, 80),
            json!({}),
            json!({"lights":[{"type":1,"status":0,"brightness":0}]}),
        ] {
            let result = illuminated(
                |op| match op {
                    Operation::Activity => Ok(json!({"state":"free"})),
                    Operation::Read => Ok(data.clone()),
                    Operation::Set(_) => panic!("unexpected change"),
                },
                || Ok(()),
                || panic!("unexpected capture"),
            );
            assert!(result.is_err());
        }
    }

    #[test]
    fn lost_confirmation_still_restores_and_reads_back() {
        let mut calls = Vec::new();
        let result = illuminated(
            |op| {
                calls.push(op);
                match op {
                    Operation::Activity => Ok(json!({"state":"free"})),
                    Operation::Read => Ok(light(0, 0)),
                    Operation::Set(true) => bail!("lost confirmation"),
                    Operation::Set(false) => Ok(Value::Null),
                }
            },
            || Ok(()),
            || panic!("unexpected capture"),
        );
        assert_eq!(result.unwrap_err().to_string(), "lost confirmation");
        assert!(calls.ends_with(&[Operation::Set(false), Operation::Read]));
    }

    #[test]
    fn capture_error_is_returned_after_restoring_light() {
        let mut on = false;
        let result = illuminated(
            |op| {
                Ok(match op {
                    Operation::Activity => json!({"state":"free"}),
                    Operation::Read => {
                        if on {
                            light(1, 100)
                        } else {
                            light(0, 0)
                        }
                    }
                    Operation::Set(value) => {
                        on = value;
                        Value::Null
                    }
                })
            },
            || Ok(()),
            || bail!("no frame"),
        );
        assert_eq!(result.unwrap_err().to_string(), "no frame");
        assert!(!on);
    }
}
