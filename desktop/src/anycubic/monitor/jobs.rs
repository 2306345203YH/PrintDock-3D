//! Kobra X broadcasts reports to every LAN client. Only a bound PrintDock
//! filename can associate a report with a job. LAN taskid -1 is not unique.
use crate::{Shared, library, now};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn phase(report: &Value) -> Option<&'static str> {
    let code = report["code"].as_i64();
    match report["state"].as_str() {
        Some("finished") => Some("finish"),
        Some("failed") => Some("failed"),
        Some("canceled" | "cancelled") => Some("cancelled"),
        Some("stoped" | "stopped") => match code {
            Some(0 | 200 | 10601) => Some("cancelled"),
            Some(_) => Some("failed"),
            None => None,
        },
        _ if report["pause"] == true || report["pause"] == 1 => Some("paused"),
        Some("paused" | "pause" | "pausing") => Some("paused"),
        Some("printing" | "resuming" | "resumed") => Some("running"),
        Some(
            "checking"
            | "init"
            | "updated"
            | "auto_leveling"
            | "preheating"
            | "hotbed_heating"
            | "nozzle_heating"
            | "nozzle_cooling"
            | "nozzle_cooling_off"
            | "hotbed_cooling_off"
            | "nozzle_purging"
            | "nozzle_wiping"
            | "frequency_sweeping"
            | "z_offset_calibrating"
            | "extfilbox_filament_feeding"
            | "ace_filament_feeding"
            | "ace_filament_unfeeding",
        ) => Some("prepare"),
        _ => None,
    }
}

pub(super) fn key(name: &str) -> Option<&str> {
    let id = name
        .strip_prefix('/')
        .unwrap_or(name)
        .strip_prefix("PrintDock-")?
        .strip_suffix(".gcode")?;
    (Uuid::parse_str(id).ok()?.simple().to_string() == id).then_some(id)
}

fn filename(data: &Value) -> Option<&str> {
    ["filename", "name"]
        .into_iter()
        .find_map(|k| data[k].as_str().filter(|v| !v.is_empty()))
}

fn task(data: &Value) -> Option<u64> {
    let id = data.get("taskid").or_else(|| data.get("task_id"))?;
    id.as_u64()
        .or_else(|| id.as_str()?.parse().ok())
        .filter(|n| *n > 0)
}

fn terminal(phase: &str) -> bool {
    matches!(phase, "finish" | "failed" | "cancelled")
}

struct Run {
    key: String,
    task: Option<u64>,
    since: Instant,
    seen: Instant,
}

#[derive(Default)]
pub(super) struct Tracker {
    active: Option<Run>,
}

impl Tracker {
    pub(super) fn info(
        &mut self,
        s: &Shared,
        device: &str,
        data: &Value,
        phase_name: &'static str,
    ) -> Result<&'static str> {
        if phase_name == "idle" {
            // Free by itself does not distinguish completion, cancellation and failure.
            // A free printer may keep the previous last_project indefinitely.
            let last = &data["last_project"];
            // Firmware may populate last_project one info poll after free.
            if self
                .active
                .as_ref()
                .is_some_and(|r| r.seen.elapsed() >= Duration::from_secs(12))
            {
                self.active = None;
            }
            if self.active.is_some()
                && let Some(end) = phase(last).filter(|v| terminal(v))
            {
                self.observe(s, device, last, end)?;
            }
            return Ok("idle");
        }
        let project = &data["project"];
        if filename(project)
            .is_some_and(|file| key(file) != self.active.as_ref().map(|r| r.key.as_str()))
        {
            self.active = None;
        }
        if phase_name == "设备忙" {
            return Ok(phase_name);
        }
        Ok(self
            .observe(s, device, project, phase_name)?
            .unwrap_or(phase_name))
    }

    pub(super) fn event(&mut self, s: &Shared, device: &str, msg: &Value) -> Result<()> {
        // A response packet or file-details reply does not describe a print.
        let action = msg["action"].as_str();
        if !matches!(
            action,
            Some("start" | "pause" | "resume" | "stop" | "finish" | "query")
        ) || (msg["state"] == "failed" && action != Some("start"))
        {
            return Ok(());
        }
        let Some(phase) = phase(msg) else {
            return Ok(());
        };
        let data = &msg["data"];
        let Some(phase) = self.observe(s, device, data, phase)? else {
            return Ok(());
        };
        s.beds.observe(device, phase, true);
        s.db()?.execute(
            "UPDATE printers SET state=?2,
            progress=CASE WHEN ?2='prepare' THEN 0 ELSE coalesce(?3,progress) END,
            current_layer=CASE WHEN ?2='prepare' THEN 0 ELSE coalesce(?4,current_layer) END,
            total_layers=CASE WHEN ?2='prepare' THEN 0 ELSE coalesce(?5,total_layers) END,
            last_seen=?6,updated_at=?6 WHERE id=?1 AND adapter='anycubic' AND mqtt_connected=1",
            params![
                device,
                phase,
                data["progress"]
                    .as_f64()
                    .filter(|p| (0.0..=100.0).contains(p)),
                data["curr_layer"].as_u64(),
                data["total_layers"].as_u64(),
                now()
            ],
        )?;
        Ok(())
    }

    fn observe(
        &mut self,
        s: &Shared,
        device: &str,
        data: &Value,
        mut phase: &'static str,
    ) -> Result<Option<&'static str>> {
        let number = task(data);
        let run = self.active.as_ref();
        let id = match filename(data) {
            Some(filename) => key(filename),
            _ => run
                .filter(|r| number.is_some() && r.task == number)
                .map(|r| r.key.as_str()),
        };
        let Some(id) = id else { return Ok(None) };
        if run
            .is_some_and(|r| r.key != id || r.task.zip(number).is_some_and(|(old, new)| old != new))
        {
            return Ok(None);
        }
        let id = id.to_owned();
        // Discard late events, including old prints manually replayed on the
        // printer. report_print also checks the binding and terminal status.
        let latest = s
            .db()?
            .query_row(
                "SELECT id,json_extract(record,'$.status') FROM library WHERE kind='jobs'
             AND json_extract(record,'$.printer_id')=? AND json_extract(record,'$.kx')=1
             ORDER BY datetime(json_extract(record,'$.submitted_at')) DESC,rowid DESC LIMIT 1",
                [device],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((bound, status)) = latest else {
            return Ok(None);
        };
        let started = matches!(status.as_str(), "打印中" | "已暂停");
        if bound != id
            || !(started
                || matches!(
                    status.as_str(),
                    "发送中" | "待设备确认" | "发送状态未知" | "准备中"
                ))
        {
            return Ok(None);
        }
        if terminal(phase) {
            if phase == "finish" && !started {
                return Ok(None);
            }
            self.active = None;
        } else {
            let run = self.active.get_or_insert_with(|| Run {
                key: id.clone(),
                task: number,
                since: Instant::now(),
                seen: Instant::now(),
            });
            run.task = run.task.or(number);
            run.seen = Instant::now();
            // OrcaSlicer #17653: an invalid file can briefly report both
            // checking and printing before stoped/10111. Require movement
            // into an actual layer, progress, or sustained printing.
            if phase == "running"
                && !started
                && run.since.elapsed() < Duration::from_secs(5)
                && !data["curr_layer"].as_u64().is_some_and(|n| n > 0)
                && !data["progress"]
                    .as_f64()
                    .is_some_and(|p| p > 0.0 && p <= 100.0)
            {
                phase = "prepare";
            }
            if phase == "prepare" {
                // Do not overwrite a pending start: record_dispatch must be
                // able to record a failure or a lost reply from the sender.
                match status.as_str() {
                    "发送中" | "发送状态未知" => return Ok(Some("prepare")),
                    "打印中" => return Ok(Some("running")),
                    "已暂停" => return Ok(Some("paused")),
                    _ => {}
                }
            }
        }
        library::report_print(s, &id, device, phase)?;
        Ok(Some(phase))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const ID: &str = "0123456789abcdef0123456789abcdef";
    const OLD: &str = "fedcba9876543210fedcba9876543210";
    const NAME: &str = "PrintDock-0123456789abcdef0123456789abcdef.gcode";

    fn fixture() -> Result<(tempfile::TempDir, Shared, Tracker)> {
        let dir = tempfile::tempdir()?;
        let app = crate::AppState::init(dir.path().into(), true)?;
        let db = app.db()?;
        db.execute("INSERT INTO printers(id,serial,name,model,adapter,host,created_at,updated_at,online,mqtt_connected,state)
            VALUES ('p','test','test','Anycubic Kobra X','anycubic','127.0.0.1','','',1,1,'idle')",[])?;
        for job in [OLD, ID] {
            let record = json!({"id":job,"printer_id":"p","kx":true,"status":"待设备确认"});
            db.execute(
                "INSERT INTO library(kind,id,record) VALUES('jobs',?,?)",
                params![job, record.to_string()],
            )?;
        }
        Ok((dir, app, Tracker::default()))
    }

    fn status(app: &Shared, job: &str) -> String {
        app.db()
            .unwrap()
            .query_row(
                "SELECT json_extract(record,'$.status') FROM library WHERE id=?",
                [job],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn event(state: &str) -> Value {
        json!({"action":"start","state":state,"code":200,"data":{"filename":format!("/{NAME}"),"taskid":"-1"}})
    }

    #[test]
    fn numeric_kx_report_resumes_only_the_named_job_and_clears_on_idle() -> Result<()> {
        let (_tmp, s, mut jobs) = fixture()?;
        let mut info = json!({"state":"busy","version":"1.1.5.8","project":{
            "filename":NAME,"print_status":1,"pause":0,"progress":43,"curr_layer":14,"total_layers":144}});
        assert_eq!(super::super::state(&info)?, "running");
        super::super::record(&s, "p", &info, &mut jobs)?;
        assert_eq!(status(&s, ID), "打印中");
        let stored = || {
            s.db()?
                .query_row(
                    "SELECT json_extract(payload_json,'$.kx_job') FROM printers WHERE id='p'",
                    [],
                    |r| r.get::<_, Option<String>>(0),
                )
                .map_err(anyhow::Error::from)
        };
        assert_eq!(stored()?.as_deref(), Some(ID));
        info["project"]["pause"] = json!(1);
        assert_eq!(super::super::state(&info)?, "paused");
        info["project"]["pause"] = json!(0);
        info["project"]["curr_layer"] = json!(0);
        assert_eq!(super::super::state(&info)?, "设备忙");
        info["state"] = json!("free");
        super::super::record(&s, "p", &info, &mut jobs)?;
        assert!(stored()?.is_none());
        Ok(())
    }

    #[test]
    fn invalid_file_and_user_cancel_are_distinct() -> Result<()> {
        for (code, expected) in [(10111, "打印失败"), (200, "已取消"), (10601, "已取消")]
        {
            let (_tmp, s, mut jobs) = fixture()?;
            jobs.event(
                &s,
                "p",
                &json!({"action":"start","code":200,"data":{"filename":NAME}}),
            )?;
            assert_eq!(status(&s, ID), "待设备确认");
            jobs.event(&s, "p", &event("checking"))?;
            jobs.event(&s, "p", &event("printing"))?;
            assert_eq!(status(&s, ID), "准备中");
            let mut stop = event("stoped");
            stop["code"] = json!(code);
            jobs.event(&s, "p", &stop)?;
            assert_eq!(status(&s, ID), expected);
            jobs.event(&s, "p", &event("printing"))?;
            assert_eq!(status(&s, ID), expected);
        }
        Ok(())
    }

    #[test]
    fn exact_report_matches_a_live_job_and_free_is_not_a_completion() -> Result<()> {
        let (_tmp, s, mut jobs) = fixture()?;
        let free = json!({"state":"free","version":"2.0.2.8","last_project":{"filename":NAME,"state":"finished","task_id":41}});
        super::super::record(&s, "p", &free, &mut jobs)?;
        assert_eq!(status(&s, ID), "待设备确认");
        let busy = json!({"state":"busy","version":"2.0.2.8","project":{"name":NAME,"state":"printing","task_id":41,
            "progress":42,"curr_layer":21,"total_layers":50}});
        super::super::record(&s, "p", &busy, &mut jobs)?;
        assert_eq!(status(&s, ID), "打印中");
        assert!(s.db()?.query_row("SELECT state='running' AND progress=42 AND current_layer=21 AND total_layers=50 FROM printers WHERE id='p'",[],|r|r.get::<_,bool>(0))?);
        jobs.event(
            &s,
            "p",
            &json!({"action":"pause","state":"paused","data":{"taskid":41}}),
        )?;
        assert_eq!(status(&s, ID), "已暂停");
        jobs.event(
            &s,
            "p",
            &json!({"action":"resume","state":"resumed","data":{"taskid":42,"filename":NAME}}),
        )?;
        assert_eq!(status(&s, ID), "已暂停");
        jobs.event(&s, "p", &event("resumed"))?;
        assert_eq!(status(&s, ID), "打印中");
        super::super::record(
            &s,
            "p",
            &json!({"state":"free","version":"2.0.2.8"}),
            &mut jobs,
        )?;
        assert_eq!(status(&s, ID), "打印中");
        super::super::record(&s, "p", &free, &mut jobs)?;
        assert_eq!(status(&s, ID), "打印完成");
        Ok(())
    }

    #[test]
    fn foreign_stale_or_ambiguous_events_cannot_change_history() -> Result<()> {
        let (_tmp, s, mut jobs) = fixture()?;
        jobs.event(&s, "other", &event("paused"))?;
        for filename in [
            format!("PrintDock-{OLD}.gcode"),
            format!("dir/{NAME}"),
            NAME.to_uppercase(),
            format!("{NAME}.bak"),
        ] {
            let mut pause = event("paused");
            pause["data"]["filename"] = json!(filename);
            jobs.event(&s, "p", &pause)?;
        }
        jobs.event(
            &s,
            "p",
            &json!({"action":"getSliceParam","state":"finished","data":{"filename":NAME}}),
        )?;
        assert_eq!(status(&s, OLD), "待设备确认");
        assert_eq!(status(&s, ID), "待设备确认");
        jobs.event(&s, "p", &event("printing"))?;
        jobs.active.as_mut().unwrap().since -= Duration::from_secs(6);
        jobs.event(&s, "p", &event("printing"))?;
        assert_eq!(status(&s, ID), "打印中");
        jobs.event(
            &s,
            "p",
            &json!({"action":"stop","state":"stoped","code":200,"data":{"taskid":-1}}),
        )?;
        jobs.active.as_mut().unwrap().seen -= Duration::from_secs(13);
        super::super::record(
            &s,
            "p",
            &json!({"state":"free","version":"2.0.2.8","last_project":{"filename":NAME,"state":"finished"}}),
            &mut jobs,
        )?;
        assert_eq!(status(&s, ID), "打印中");
        jobs.event(&s, "p", &event("finished"))?;
        assert_eq!(status(&s, ID), "打印完成");
        Ok(())
    }
}
