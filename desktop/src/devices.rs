mod availability;
mod discovery;
mod studio;
mod studio_links;
pub use availability::Availability;
pub use discovery::Candidates;
pub use studio::{studio, studio_config};

use crate::{Api, ApiError, Shared, cloud, now, printer, set_secret};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{delete, post},
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::IpAddr;
use uuid::Uuid;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/printers/{id}/command", post(command))
        .route("/api/printers/{id}/light", post(light))
}

pub fn management() -> Router<Shared> {
    Router::new()
        .route("/api/lan/discover", post(discovery::discover))
        .route("/api/lan/subnet-scan", post(discovery::subnet))
        .route("/api/printers/manual", post(manual))
        .route("/api/printers/import-bambu-studio-lan", post(import_studio))
        .route("/api/printers/{id}", delete(remove))
}

pub(crate) fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || matches!(v.octets(), [100, 64..=127, _, _])
        }
        IpAddr::V6(v) => v.is_unique_local() || v.is_loopback() || v.is_unicast_link_local(),
    }
}

fn mask(serial: &str) -> String {
    if serial.len() <= 4 || !serial.is_ascii() {
        return "••••".into();
    }
    format!("••••{}", &serial[serial.len() - 4..])
}

fn public_printer(row: &Row<'_>, remote: bool) -> rusqlite::Result<Value> {
    let text = |field: &str| row.get::<_, String>(field);
    let number = |field: &str| row.get::<_, Option<f64>>(field);
    let serial = text("serial")?;
    let masked = mask(&serial);
    let adapter = text("adapter")?;
    let host = text("host")?;
    let redact = |value: &str| {
        if remote && !host.is_empty() {
            value.replace(&host, "本地已绑定").replace(&serial, &masked)
        } else {
            value.replace(&serial, &masked)
        }
    };
    let mut error = text("connection_error")?;
    let mut model = text("model")?;
    if adapter == "bambu"
        && let Some(name) = printer::machine_name(&serial, &model)
    {
        model = name;
    }
    if remote && !error.is_empty() {
        error = "连接失败，请在本机检查".into();
    }
    let mut item = json!({
        "id":text("id")?,"serial_masked":masked,"name":redact(&text("name")?),
        "model":redact(&model),"source":text("source")?,"adapter":adapter,"host":redact(&host),
        "online":row.get::<_,bool>("online")?,"mqtt_connected":row.get::<_,bool>("mqtt_connected")?,
        "firmware_control":row.get::<_,bool>("firmware_control")?,"firmware":redact(&text("firmware")?),
        "state":redact(&text("state")?),"progress":number("progress")?,
        "current_layer":row.get::<_,i64>("current_layer")?,"total_layers":row.get::<_,i64>("total_layers")?,
        "nozzle_temp":number("nozzle_temp")?,"nozzle_target":number("nozzle_target")?,
        "bed_temp":number("bed_temp")?,"bed_target":number("bed_target")?,
        "last_seen":row.get::<_,Option<String>>("last_seen")?,"connection_error":redact(&error),
        "created_at":text("created_at")?, "updated_at":text("updated_at")?
    });
    if adapter == "moonraker" && model == "Snapmaker U1" && item["online"] == true {
        let payload: Value = serde_json::from_str(&text("payload_json")?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                row.as_ref().column_index("payload_json").unwrap(),
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?;
        if let Some(tools) = payload["tools"].as_array().filter(|tools| tools.len() == 4) {
            item["active_tool"] = json!(payload["active_tool"].as_u64().filter(|n| *n < 4));
            item["tools"]=Value::Array(tools.iter().map(|tool|json!({
                "temperature":tool["temperature"].as_f64(),"target":tool["target"].as_f64()
            })).collect());
        }
    }
    Ok(item)
}

pub fn dashboard(s: &Shared, remote: bool) -> Api<Json<Value>> {
    let db = s.db()?;
    let mut query = db.prepare("SELECT * FROM printers ORDER BY name COLLATE NOCASE")?;
    let mut printers = Vec::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let mut p = public_printer(row, remote)?;
        let status = Availability::from_row(s, &db, row)?;
        p["bed_check"] = status.bed;
        p["availability"] = json!(status.code);
        p["availability_reason"] = json!(status.reason);
        p["manual_check_id"] = json!(status.manual_check_id);
        printers.push(p);
    }
    if remote {
        return Ok(Json(
            json!({"remote":true,"printers":printers,"accounts":[],"interfaces":[],"bambu_studio":null}),
        ));
    }
    let mut links = db.prepare(
        "SELECT account_id FROM account_printers WHERE printer_id=? ORDER BY account_id",
    )?;
    for item in &mut printers {
        let id = item["id"].as_str().context("设备编号缺失")?;
        let ids = links
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        item["account_ids"] = json!(ids);
    }
    let mut query=db.prepare("SELECT a.id,a.email,a.uid,a.region,a.created_at,a.updated_at,count(ap.printer_id)
        FROM accounts a LEFT JOIN account_printers ap ON ap.account_id=a.id GROUP BY a.id ORDER BY a.created_at")?;
    let accounts=query.query_map([],|r|Ok(json!({
        "id":r.get::<_,String>(0)?,"email":r.get::<_,String>(1)?,"uid":r.get::<_,String>(2)?,
        "region":r.get::<_,String>(3)?,"created_at":r.get::<_,String>(4)?,"updated_at":r.get::<_,String>(5)?,
        "printer_count":r.get::<_,i64>(6)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut result = json!({"remote":false,"printers":printers,"accounts":accounts,"interfaces":discovery::interfaces()?});
    // Studio may be rewriting its optional config while the dashboard refreshes.
    match studio::inventory(s) {
        Ok(info) => result["bambu_studio"] = info,
        Err(_) => result["studio_error"] = json!("无法读取 Bambu Studio 配置，请在本机检查。"),
    }
    Ok(Json(result))
}

pub fn bind(
    s: &Shared,
    host: &str,
    serial: &str,
    access_code: &str,
    name: &str,
    model: &str,
) -> Result<String> {
    save_lan(s, host, serial, access_code, name, model, false)
}

fn save_lan(
    s: &Shared,
    host: &str,
    serial: &str,
    access_code: &str,
    name: &str,
    model: &str,
    from_studio: bool,
) -> Result<String> {
    let host = host
        .trim()
        .parse::<IpAddr>()
        .context("请填写打印机的局域网 IP 地址。")?;
    ensure!(local(host), "只允许绑定本机和局域网设备。");
    let serial = serial.trim();
    ensure!(
        !serial.is_empty()
            && serial.len() <= 64
            && serial.bytes().all(|b| b.is_ascii_alphanumeric()),
        "请填写正确的打印机序列号。"
    );
    ensure!(
        !access_code.trim().is_empty()
            && access_code.len() <= 64
            && !access_code.contains(char::is_control),
        "请填写 LAN 访问码。"
    );
    let id = Uuid::new_v5(&Uuid::NAMESPACE_DNS, serial.to_ascii_lowercase().as_bytes()).to_string();
    let mut db = s.db()?;
    if from_studio {
        printer::verify_studio(&host.to_string(), serial, access_code)?;
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if from_studio {
        let registered: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM printers WHERE adapter='bambu' AND serial=? AND host<>'')",
            [serial],
            |r| r.get(0),
        )?;
        ensure!(!registered, "此设备已登记局域网连接，请刷新设备列表");
    }
    tx.execute("INSERT INTO printers(id,host,serial,name,model,state,firmware_control,created_at,updated_at)
        VALUES(?1,?2,?3,coalesce(nullif(?4,''),nullif(?5,''),'Bambu 打印机'),?5,'已登记',0,?6,?6)
        ON CONFLICT(id) DO UPDATE SET host=excluded.host,serial=excluded.serial,
        name=coalesce(nullif(?4,''),name),model=coalesce(nullif(?5,''),model),
        state=excluded.state,online=0,firmware_control=0,mqtt_connected=0,connection_error='',
        progress=0,current_layer=0,total_layers=0,nozzle_temp=NULL,nozzle_target=NULL,bed_temp=NULL,bed_target=NULL,
        payload_json='{}',updated_at=excluded.updated_at",
        params![id,host.to_string(),serial,name.trim(),model.trim(),now()])?;
    if from_studio {
        tx.execute(
            "UPDATE printers SET source='studio_lan' WHERE id=? AND account_id IS NULL",
            [&id],
        )?;
    }
    set_secret(s, "printers", &id, Some(json!(access_code)))?;
    tx.commit()?;
    printer::start(s, &id)?;
    Ok(id)
}

#[derive(Deserialize)]
struct Manual {
    host: String,
    access_code: String,
    #[serde(default)]
    serial: String,
    #[serde(default)]
    candidate_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
}

async fn manual(State(s): State<Shared>, Json(mut body): Json<Manual>) -> Api<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        if !body.candidate_id.is_empty() {
            let found = discovery::candidate(&s, &body.candidate_id)?;
            body.host = found.host;
            if let Some(serial) = found.serial {
                if !body.serial.trim().is_empty() && body.serial.trim() != serial {
                    return Err(ApiError(
                        400,
                        "序列号与发现的设备不匹配，请重新扫描。".into(),
                    ));
                }
                body.serial = serial;
            }
            if body.name.trim().is_empty() {
                body.name = found.name
            }
            if body.model.trim().is_empty() {
                body.model = found.model
            }
        }
        let id = bind(
            &s,
            &body.host,
            &body.serial,
            &body.access_code,
            &body.name,
            &body.model,
        )?;
        let printer = s
            .db()?
            .query_row("SELECT * FROM printers WHERE id=?", [id], |row| {
                public_printer(row, false)
            })?;
        Ok(Json(
            json!({"printer":printer,"message":"已登记，正在连接本地 MQTT。"}),
        ))
    })
    .await?
}

#[derive(Deserialize)]
struct Import {
    candidate_id: String,
}
async fn import_studio(State(s): State<Shared>, Json(body): Json<Import>) -> Api<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        let found=discovery::candidate(&s,&body.candidate_id)?;
        let serial=found.serial.as_deref().ok_or_else(||ApiError(400,"未匹配本机 Studio 保存记录，请手动绑定。".into()))?;
        let config=studio::config(&s)?;
        let (code,label)=studio::saved_code(&config,serial).ok_or_else(||ApiError(404,"Studio 中没有该设备的保存访问码。".into()))?;
        let id=save_lan(&s,&found.host,serial,&code,&found.name,&found.model,true)?;
        Ok(Json(json!({"ok":true,"id":id,"message":format!("已加密导入 Studio 的{label}，正在验证 MQTT 连接。")})))
    }).await?
}

async fn remove(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        let mut db = s.db()?;
        let tx = db.transaction()?;
        let adapter: String = tx
            .query_row(
                "DELETE FROM printers WHERE id=? RETURNING adapter",
                [&id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| ApiError(404, "未找到打印机。".into()))?;
        tx.execute("DELETE FROM account_printers WHERE printer_id=?", [&id])?;
        let bambu = adapter == "bambu";
        set_secret(
            &s,
            if bambu { "printers" } else { "adapter_keys" },
            &id,
            None,
        )?;
        tx.commit()?;
        s.beds.invalidate(&id);
        if bambu {
            printer::stop(&s, &id)
        } else if adapter == "anycubic" {
            crate::anycubic::stop(&s, &id)
        } else {
            cloud::stop_http(&s, &id)
        }
        Ok(Json(json!({"ok":true})))
    })
    .await?
}

#[derive(Deserialize)]
struct Command {
    command: String,
}
#[derive(Deserialize)]
struct Light {
    on: bool,
}

async fn command(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<Command>,
) -> Api<Json<Value>> {
    if !matches!(body.command.as_str(), "pause" | "resume" | "stop") {
        return Err(ApiError(400, "仅允许暂停、继续或停止当前打印。".into()));
    }
    control(s, id, body.command).await
}
async fn light(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<Light>,
) -> Api<Json<Value>> {
    control(
        s,
        id,
        (if body.on { "light_on" } else { "light_off" }).into(),
    )
    .await
}

fn authorize(db: &Connection, id: &str, cmd: &str) -> Api<String> {
    let (adapter,active,state):(String,bool,String)=db.query_row(
        "SELECT adapter, mqtt_connected AND firmware_control AND host<>'', lower(state) FROM printers WHERE id=?",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or_else(||ApiError(404,"未找到打印机。".into()))?;
    if !active {
        return Err(ApiError(
            409,
            "设备未连接、仅限云端查看或固件限制本地控制。".into(),
        ));
    }
    if !match cmd {
        "pause" => matches!(state.as_str(), "running" | "prepare"),
        "resume" => matches!(state.as_str(), "pause" | "paused"),
        "stop" => matches!(state.as_str(), "running" | "prepare" | "pause" | "paused"),
        "light_on" | "light_off" => adapter == "bambu",
        _ => false,
    } {
        return Err(ApiError(409, "当前设备或状态不适合执行该命令。".into()));
    }
    Ok(adapter)
}

async fn control(s: Shared, id: String, cmd: String) -> Api<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        let adapter = authorize(&s.db()?, &id, &cmd)?;
        if adapter == "bambu" {
            printer::command(&s, &id, &cmd)?
        } else {
            cloud::command(&s, &id, &cmd)?
        }
        Ok(Json(
            json!({"ok":true,"message":"控制命令已发送，请查看设备状态。"}),
        ))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute("INSERT INTO printers(id,serial,name,host,account_id,connection_error,payload_json,created_at,updated_at)
            VALUES('device','TESTSN123456789','TESTSN123456789 192.168.1.55','192.168.1.55','secret-account',
            'private error','private payload',?,?)",params![now(),now()])?;
        Ok(db)
    }

    #[test]
    fn only_expose_u1_temperatures_and_active_tool() -> Result<()> {
        let db = database()?;
        let payload = json!({"active_tool":3,"secret":"private","tools":[
            {"temperature":21}, {"temperature":22}, {"temperature":23},
            {"temperature":24,"target":210,"serial":"private"}
        ]});
        db.execute(
            "UPDATE printers SET adapter='moonraker',model='Snapmaker U1',online=1,connection_error='',payload_json=?",
            [payload.to_string()],
        )?;
        for remote in [true, false] {
            let item = db.query_row("SELECT * FROM printers", [], |r| public_printer(r, remote))?;
            assert_eq!(item["active_tool"], 3);
            assert_eq!(item["tools"][3]["temperature"], 24.0);
            assert_eq!(item["tools"][3]["target"], 210.0);
            assert!(item["tools"][0]["target"].is_null());
            assert!(!item.to_string().contains("private"));
        }
        Ok(())
    }

    #[test]
    fn dashboard_hides_identity_and_remote_boundaries() -> Result<()> {
        let db = database()?;
        for remote in [true, false] {
            let item = db.query_row("SELECT * FROM printers", [], |r| public_printer(r, remote))?;
            let text = item.to_string();
            assert_eq!(item["serial_masked"], "••••6789");
            for hidden in ["TESTSN", "secret-account", "private payload"] {
                assert!(!text.contains(hidden))
            }
            assert_eq!(text.contains("192.168.1.55"), !remote);
            assert_eq!(text.contains("private error"), !remote);
        }
        Ok(())
    }

    #[test]
    fn commands_require_connected_authorized_device_and_matching_state() -> Result<()> {
        let db = database()?;
        assert_eq!(authorize(&db, "missing", "stop").unwrap_err().0, 404);
        assert!(authorize(&db, "device", "pause").is_err());
        db.execute(
            "UPDATE printers SET mqtt_connected=1,firmware_control=1,state='running'",
            [],
        )?;
        assert!(authorize(&db, "device", "pause").is_ok());
        assert!(authorize(&db, "device", "resume").is_err());
        db.execute("UPDATE printers SET state='paused',adapter='moonraker'", [])?;
        assert!(authorize(&db, "device", "resume").is_ok());
        assert!(authorize(&db, "device", "light_on").is_err());
        db.execute("UPDATE printers SET adapter='bambu',host=''", [])?;
        assert!(authorize(&db, "device", "stop").is_err());
        db.execute(
            "UPDATE printers SET host='192.168.1.55',firmware_control=0",
            [],
        )?;
        assert!(authorize(&db, "device", "stop").is_err());
        Ok(())
    }
}
