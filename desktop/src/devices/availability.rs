//! Eligibility for a new job, independent of the slicer's material checks.
use super::{Connection, Result, Row, Shared, Value, printer};
use anyhow::Context;

pub struct Availability {
    pub state: String,
    pub bed: Value,
    pub manual_check_id: Option<String>,
    pub code: &'static str,
    pub reason: &'static str,
}

impl Availability {
    pub fn read(s: &Shared, db: &Connection, id: &str) -> Result<Self> {
        let mut stmt = db.prepare_cached("SELECT * FROM printers WHERE id=?")?;
        let mut rows = stmt.query([id])?;
        Self::from_row(s, db, rows.next()?.context("未找到打印机")?)
    }

    pub(super) fn from_row(s: &Shared, db: &Connection, r: &Row<'_>) -> Result<Self> {
        let id = r.get_ref("id")?.as_str()?;
        let state: String = r.get("state")?;
        let online = r.get::<_, bool>("online")?
            && r.get::<_, bool>("mqtt_connected")?
            && r.get::<_, Option<String>>("last_seen")?
                .is_some_and(|v| !v.is_empty());
        let bed = s.beds.summary(id, &state, online);
        let mut manual_check_id = None;
        let (code, reason) = if !online {
            ("offline", "未收到设备的实时状态")
        } else if matches!(state.as_str(), "running" | "prepare" | "pause" | "paused") {
            ("busy", "任务尚未结束，设备未空闲")
        } else if crate::library::pending(db, id)? {
            ("busy", "已有任务正在发送或等待设备确认")
        } else if state == "failed" {
            ("attention", "请在机身处理上次任务的错误")
        } else if !matches!(state.as_str(), "idle" | "finish" | "已取消") {
            ("attention", "设备尚未确认空闲")
        } else if r.get_ref("host")?.as_str()?.is_empty() {
            ("attention", "仅有云端状态，请先绑定局域网以检查盘面")
        } else {
            inspect(r, &bed, &mut manual_check_id)?
        };
        Ok(Self {
            state,
            bed,
            manual_check_id,
            code,
            reason,
        })
    }
}

fn inspect(
    r: &Row<'_>,
    bed: &Value,
    manual_check_id: &mut Option<String>,
) -> Result<(&'static str, &'static str)> {
    let adapter = r.get_ref("adapter")?.as_str()?;
    let model = r.get_ref("model")?.as_str()?;
    let u1 = adapter == "moonraker" && model == "Snapmaker U1";
    if !u1 && !matches!(adapter, "bambu" | "anycubic") {
        return Ok(("attention", "此连接无法自动检查盘面"));
    }
    let payload: Value = serde_json::from_str(r.get_ref("payload_json")?.as_str()?)?;
    let manual = bed["status"] == "manual" && bed["confirmed_at"].is_string();
    if bed["status"] == "present" {
        return Ok(("occupied", "疑似有物品，请清盘后重新检查"));
    }
    if u1 && payload["idle_safe"] != true {
        return Ok(("attention", "请核对 U1 异常、暂停或断电续打状态"));
    }
    if adapter == "bambu"
        && !payload["print_error"].is_null()
        && payload["print_error"] != 0
        && payload["print_error"] != "0"
    {
        return Ok(("attention", "设备报告打印错误，请在机身处理"));
    }
    if matches!(bed["status"].as_str(), Some("uncertain" | "unavailable")) {
        *manual_check_id = bed["check_id"].as_str().map(str::to_owned);
    }
    if u1 && payload["low_bed"] == true && !manual {
        return Ok(("attention", "热床处于低位，摄像头未覆盖整盘，请在机旁核实"));
    }
    match bed["status"].as_str() {
        Some("manual") if manual => {}
        Some("unavailable") => return Ok(("attention", "摄像头不可用，请检查连接和权限")),
        Some("uncertain") => return Ok(("attention", "无法确认盘面已清空，请检查画面后复查")),
        Some("capturing" | "checking") => return Ok(("checking", "正在检测盘面，请稍候")),
        Some("clear") if bed["frame_id"].is_string() && bed["captured_at"].is_string() => {}
        _ => return Ok(("checking", "等待自动检查盘面")),
    }
    let kx = adapter == "anycubic";
    if kx && (model != crate::three_mf::kx::MODEL || r.get_ref("state")?.as_str()? != "idle") {
        return Ok(("attention", "Kobra X 尚未确认空闲"));
    }
    if !u1 && !kx {
        let serial = r.get_ref("serial")?.as_str()?;
        if !r.get::<_, bool>("firmware_control")? {
            return Ok(("manual", "固件未授权网页直发"));
        }
        if !printer::machine_name(serial, model)
            .is_some_and(|name| printer::ams::check_machine(serial, &name).is_ok())
        {
            return Ok(("manual", "本机型需在机身或 Studio 操作"));
        }
        if printer::ams::missing_card(serial, &payload["sdcard"]) {
            return Ok(("attention", "未检测到存储卡，请在机身检查"));
        }
        if !matches!(
            payload["nozzle_diameter"].as_f64(),
            Some(0.2 | 0.4 | 0.6 | 0.8)
        ) {
            return Ok(("attention", "未确认可用的喷嘴直径"));
        }
    }
    Ok((
        "ready",
        if manual {
            "已手动确认清盘，5 分钟内可提交一次"
        } else {
            "设备空闲，未见残件。发送前仍需核对切片和耗材"
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::json;

    #[test]
    fn availability_depends_on_the_current_device_and_frame() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let s = crate::AppState::init(temp.path().into(), true)?;
        let db = s.db()?;
        db.execute("INSERT INTO printers(id,name,serial,host,created_at,updated_at,model,adapter,state,online,mqtt_connected,payload_json)
            VALUES ('p','U1','mock','127.0.0.1','','','Snapmaker U1','moonraker','idle',1,1,?1)",
            [json!({"idle_safe":true}).to_string()])?;
        let code = || Availability::read(&s, &db, "p").map(|a| a.code);
        assert_eq!(code()?, "offline");
        db.execute("UPDATE printers SET last_seen=?", [crate::now()])?;
        assert_eq!(code()?, "checking");
        for state in ["finish", "idle", "已取消"] {
            db.execute("UPDATE printers SET state=?", [state])?;
            for (result, expected) in [
                ("clear", "ready"),
                ("present", "occupied"),
                ("checking", "checking"),
                ("capturing", "checking"),
                ("uncertain", "attention"),
                ("unavailable", "attention"),
            ] {
                s.beds.mock_check("p", state, result);
                assert_eq!(code()?, expected);
            }
        }
        for state in [
            "running",
            "prepare",
            "paused",
            "pause",
            "failed",
            "正在调平",
            "unknown",
        ] {
            db.execute("UPDATE printers SET state=?", [state])?;
            s.beds.mock_check("p", state, "clear");
            assert_ne!(code()?, "ready");
        }
        s.beds.mock_check("p", "idle", "clear");
        db.execute(
            "UPDATE printers SET state='idle',payload_json=?",
            [json!({"low_bed":true,"idle_safe":true}).to_string()],
        )?;
        assert_eq!(code()?, "attention");
        db.execute("UPDATE printers SET state='idle',payload_json='{}'", [])?;
        assert_eq!(code()?, "attention");
        db.execute(
            "UPDATE printers SET adapter='anycubic', model='Anycubic Kobra X'",
            [],
        )?;
        assert_eq!(code()?, "ready");
        db.execute("UPDATE printers SET state='finish'", [])?;
        s.beds.mock_check("p", "finish", "clear");
        assert_eq!(code()?, "attention");
        db.execute("UPDATE printers SET state='idle'", [])?;
        s.beds.mock_check("p", "idle", "clear");
        db.execute(
            "UPDATE printers SET adapter='bambu',serial='039mock',model='A1',firmware_control=1",
            [],
        )?;
        for (payload, expected) in [
            (json!({"nozzle_diameter":0.4,"sdcard":false}), "attention"),
            (json!({"print_error":43,"nozzle_diameter":0.4}), "attention"),
            (
                json!({"nozzle_diameter":0.4,"sdcard":true,"print_error":0}),
                "ready",
            ),
        ] {
            db.execute("UPDATE printers SET payload_json=?", [payload.to_string()])?;
            assert_eq!(code()?, expected);
        }
        db.execute("UPDATE printers SET firmware_control=0", [])?;
        assert_eq!(code()?, "manual");
        for (online, connected) in [(false, true), (true, false), (false, false)] {
            db.execute(
                "UPDATE printers SET online=?,mqtt_connected=?",
                params![online, connected],
            )?;
            assert_eq!(code()?, "offline");
        }
        Ok(())
    }
}
