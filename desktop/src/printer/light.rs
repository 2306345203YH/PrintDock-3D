use super::{Link, Live, Shared, text_value, writable};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{sync::MutexGuard, time::Duration};

pub(super) fn payload(on: bool) -> Value {
    json!({"system":{
        "command":"ledctrl","led_node":"chamber_light","led_mode":if on {"on"}else{"off"},
        "led_on_time":500,"led_off_time":500,"loop_times":0,"interval_time":0
    }})
}

// Some devices also report a flashing work_light. Never read or change it.
fn chamber(live: &Live) -> Option<bool> {
    let mut nodes = live
        .report
        .get("lights_report")?
        .as_array()?
        .iter()
        .filter(|item| item["node"] == "chamber_light");
    let mode = nodes.next()?["mode"].as_str()?;
    match (mode, nodes.next()) {
        ("on", None) => Some(true),
        ("off", None) => Some(false),
        _ => None,
    }
}

fn idle(live: &Live) -> Result<()> {
    ensure!(
        matches!(live.status().as_deref(), Some("idle" | "finish")),
        "仅在打印机空闲或打印结束时临时补光"
    );
    if let Some(error) = live.report.get("print_error") {
        ensure!(
            text_value(error).as_deref() == Some("0"),
            "请先处理设备错误，未开启补光"
        );
    }
    Ok(())
}

fn initially_off(live: &Live) -> Result<()> {
    idle(live)?;
    match chamber(live) {
        Some(false) => Ok(()),
        Some(true) => bail!("舱灯已开启，未改变原有灯光"),
        None => bail!("无法确认舱灯状态，未改变原有灯光"),
    }
}

fn confirmed(live: &Live, before: u64, target: Option<bool>) -> bool {
    live.light_reports > before && target.is_none_or(|on| chamber(live) == Some(on))
}

fn readback<'a>(
    link: &'a Link,
    live: MutexGuard<'a, Live>,
    target: Option<bool>,
) -> Result<MutexGuard<'a, Live>> {
    let before = live.light_reports;
    let sequence = live.sequence.clone();
    // P1P must not receive repeated pushall requests; wait for a native delta.
    if !link.serial.starts_with("01S") {
        link.pushall(live.authorized(link.local)?)?;
    }
    let (live, _) = link
        .changed
        .wait_timeout_while(live, Duration::from_secs(5), |s| {
            s.authorized(link.local).is_ok()
                && s.sequence == sequence
                && !confirmed(s, before, target)
                && !(target.is_some()
                    && matches!(s.reply.as_deref(), Some("fail" | "failed" | "error")))
        })
        .unwrap();
    live.authorized(link.local)?;
    ensure!(
        live.sequence == sequence,
        "设备连接已变化，无法核实舱灯状态"
    );
    if target.is_some() && matches!(live.reply.as_deref(), Some("fail" | "failed" | "error")) {
        bail!("打印机拒绝操作舱灯");
    }
    ensure!(confirmed(&live, before, target), "未收到新的舱灯状态确认");
    Ok(live)
}

struct Restore<'a> {
    link: &'a Link,
    sequence: Option<String>,
}

impl Restore<'_> {
    fn off(&mut self) -> Result<()> {
        let Some(sequence) = self.sequence.take() else {
            return Ok(());
        };
        let mut live = self.link.live.lock().unwrap();
        live.authorized(self.link.local)?;
        ensure!(live.sequence == sequence, "补光期间设备连接已变化");
        self.link.enqueue(&mut live, payload(false))?;
        drop(readback(self.link, live, Some(false))?);
        Ok(())
    }
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        // The normal path reports failures to the caller. Also switch back
        // if the camera callback unwinds.
        if self.off().is_err() {
            eprintln!("补光中断，未能确认舱灯关闭，请在机身检查")
        }
    }
}

pub fn with_light(
    s: &Shared,
    id: &str,
    capture: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let link = writable(s, id)?;
    let _busy = link
        .operation
        .try_lock()
        .map_err(|_| anyhow::anyhow!("设备正在接收其他命令，未开启补光"))?;
    ensure!(
        !crate::library::pending(&s.db()?, id)?,
        "设备有待确认的打印任务，未开启补光"
    );
    let live = link.live.lock().unwrap();
    initially_off(&live)?;
    let mut live = readback(&link, live, None).context("无法重新确认舱灯已关闭，未改变原有灯光")?;
    initially_off(&live)?;
    link.enqueue(&mut live, payload(true))?;
    let mut restore = Restore {
        link: &link,
        sequence: Some(live.sequence.clone()),
    };
    let frame = readback(&link, live, Some(true)).and_then(|live| {
        // A single exposure interval; the condition variable releases the
        // MQTT state lock and interrupts the wait on disconnect or task change.
        let (live, elapsed) = link
            .changed
            .wait_timeout_while(live, Duration::from_secs(1), |s| {
                s.authorized(link.local).is_ok() && idle(s).is_ok() && chamber(s) == Some(true)
            })
            .unwrap();
        ensure!(
            elapsed.timed_out()
                && live.authorized(link.local).is_ok()
                && idle(&live).is_ok()
                && chamber(&live) == Some(true),
            "补光期间设备或灯光状态改变，已取消取图"
        );
        drop(live);
        capture()
    });
    restore
        .off()
        .context("未确认舱灯恢复关闭，请立即在打印机上检查")?;
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use rumqttc::{Client, MqttOptions, Request};
    use std::{
        sync::{Arc, Mutex, mpsc},
        thread,
        time::Instant,
    };

    fn status(mode: &str) -> Value {
        json!({"command":"push_status","gcode_state":"FINISH","flag3":0,"print_error":0,
            "lights_report":[{"node":"work_light","mode":"flashing"},{"node":"chamber_light","mode":mode}]})
    }

    #[test]
    fn only_one_confirmed_off_chamber_can_be_used() {
        let mut live = Live::default();
        live.merge(status("off").as_object().unwrap(), false);
        initially_off(&live).unwrap();
        let before = live.light_reports;
        live.ack = true;
        live.reply = Some("success".into());
        live.merge(
            json!({"command":"push_status","nozzle_temper":25})
                .as_object()
                .unwrap(),
            false,
        );
        assert!(!confirmed(&live, before, Some(false)));
        live.merge(status("on").as_object().unwrap(), false);
        assert!(confirmed(&live, before, Some(true)));
        assert!(!confirmed(&live, before, Some(false)));
        for change in [
            json!({"lights_report":null}),
            json!({"lights_report":[{"node":"work_light","mode":"off"}]}),
            json!({"lights_report":[{"node":"chamber_light","mode":"off"},{"node":"chamber_light","mode":"on"}]}),
            status("on"),
            status("flashing"),
            json!({"gcode_state":"RUNNING"}),
            json!({"print_error":42}),
        ] {
            live.merge(status("off").as_object().unwrap(), false);
            live.merge(change.as_object().unwrap(), false);
            assert!(initially_off(&live).is_err());
        }
    }

    #[test]
    fn camera_failure_still_switches_off_and_waits_for_a_report() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = crate::AppState::init(dir.path().into(), true)?;
        app.db()?.execute("INSERT INTO printers(id,serial,name,host,online,mqtt_connected,firmware_control,state,created_at,updated_at)
            VALUES('p','331TEST','test','127.0.0.1',1,1,1,'finish','x','x')",[])?;
        // No MQTT polling: drain the client's in-memory queue only.
        let (client, mut conn) = Client::new(MqttOptions::new("test", "example.invalid", 8883), 16);
        let mut live = Live {
            client: Some(client),
            ..Live::default()
        };
        live.merge(status("off").as_object().unwrap(), false);
        let link = Arc::new(Link {
            id: "p".into(),
            serial: "331TEST".into(),
            host: "127.0.0.1".into(),
            local: true,
            username: "test".into(),
            password: "test".into(),
            live: Mutex::new(live),
            changed: Default::default(),
            operation: Default::default(),
        });
        app.links.0.lock().unwrap().insert("p".into(), link.clone());
        let (tx, rx) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                with_light(&app, "p", || {
                    assert!(link.operation.try_lock().is_err());
                    assert_eq!(chamber(&link.live.lock().unwrap()), Some(true));
                    tx.send(()).unwrap();
                    bail!("模拟取图失败")
                })
            });
            for (count, mode) in [(1, "off"), (3, "on"), (5, "off")] {
                if count == 5 {
                    rx.recv_timeout(Duration::from_secs(4)).unwrap();
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                while conn.eventloop.pending.len() < count {
                    conn.eventloop.clean();
                    assert!(Instant::now() < deadline, "未收到模拟请求");
                    thread::yield_now();
                }
                if count > 1 {
                    let Request::Publish(packet) = &conn.eventloop.pending[count - 2] else {
                        panic!("未发送舱灯请求")
                    };
                    let msg: Value = serde_json::from_slice(&packet.payload).unwrap();
                    assert_eq!(msg["system"]["led_node"], "chamber_light");
                    assert_eq!(msg["system"]["led_mode"], mode);
                }
                assert!(!worker.is_finished());
                link.live
                    .lock()
                    .unwrap()
                    .merge(status(mode).as_object().unwrap(), false);
                link.changed.notify_all();
            }
            assert_eq!(
                worker.join().unwrap().unwrap_err().to_string(),
                "模拟取图失败"
            );
        });
        assert_eq!(chamber(&link.live.lock().unwrap()), Some(false));
        assert!(link.operation.try_lock().is_ok());
        Ok(())
    }
}
