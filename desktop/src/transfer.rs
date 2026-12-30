//! Local-only, explicit transfer of LAN devices and slicer presets. No cloud sessions.
use crate::{Shared, anycubic, cloud, devices, now, printer, secrets, three_mf};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, net::IpAddr, path::Path};
use uuid::Uuid;

const MAGIC: &str = "PrintDock-LAN-1.";
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Device {
    id: String,
    adapter: String,
    serial: String,
    name: String,
    model: String,
    host: String,
    key: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    id: String,
    name: String,
    machine: String,
    nozzle: String,
    material: String,
    settings: Value,
    updated_at: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    devices: Vec<Device>,
    presets: Vec<Preset>,
}

impl Device {
    fn section(&self) -> Option<&'static str> {
        match self.adapter.as_str() {
            "bambu" => Some("printers"),
            "moonraker" | "octoprint" => Some("adapter_keys"),
            _ => None,
        }
    }
    fn validate(&self) -> Result<()> {
        for field in [&self.name, &self.id, &self.model, &self.serial, &self.host] {
            ensure!(
                field.len() <= 512 && !field.chars().any(char::is_control),
                "设备字段无效"
            );
        }
        ensure!(
            !self.name.is_empty() && self.key.is_some() == self.section().is_some(),
            "缺少设备信息"
        );
        match self.adapter.as_str() {
            "bambu" => {
                ensure!(
                    devices::local(self.host.parse()?)
                        && (1..=64).contains(&self.serial.len())
                        && self.serial.bytes().all(|c| c.is_ascii_alphanumeric())
                        && Uuid::new_v5(
                            &Uuid::NAMESPACE_DNS,
                            self.serial.to_ascii_lowercase().as_bytes()
                        )
                        .to_string()
                            == self.id
                        && self.key.as_deref().is_some_and(|k| !k.trim().is_empty()
                            && k.len() <= 64
                            && !k.chars().any(char::is_control)),
                    "拓竹设备信息不匹配"
                );
            }
            "anycubic" => ensure!(
                self.model == three_mf::kx::MODEL
                    && self.host.parse::<std::net::Ipv4Addr>()?.is_private()
                    && self.id == self.serial
                    && self
                        .id
                        .strip_prefix("kx-")
                        .is_some_and(|v| Uuid::parse_str(v).is_ok()),
                "KX 地址或编号无效"
            ),
            "moonraker" | "octoprint" => {
                let url = reqwest::Url::parse(&self.host)?;
                let h = url
                    .host_str()
                    .context("缺少设备地址")?
                    .trim_matches(['[', ']']);
                let port = url.port_or_known_default().context("缺少设备端口")?;
                let expected = Uuid::new_v5(
                    &Uuid::NAMESPACE_URL,
                    format!("{}:{h}:{port}", self.adapter).as_bytes(),
                );
                ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                        && (h.parse::<IpAddr>().is_ok_and(devices::local)
                            || h.ends_with(".local")
                            || h == "localhost")
                        && self.id == expected.to_string()
                        && self.serial == format!("local-{}", &expected.simple().to_string()[..12])
                        && self.key.as_deref().is_some_and(|v| v.len() <= 300
                            && v.bytes().all(|b| b.is_ascii_graphic() || b == b' ')),
                    "本地 API 设备信息不匹配"
                );
            }
            _ => bail!("不支持该设备类型"),
        }
        Ok(())
    }
}

impl Transfer {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.devices.is_empty() || !self.presets.is_empty(),
            "没有可迁移的局域网设备或预设"
        );
        let mut seen = HashSet::new();
        for d in &self.devices {
            d.validate()?;
            ensure!(seen.insert(&d.id), "配置包含重复设备");
        }
        for p in &self.presets {
            ensure!(
                Uuid::parse_str(&p.id).is_ok()
                    && seen.insert(&p.id)
                    && (1..=50).contains(&p.name.chars().count()),
                "预设编号或名称无效"
            );
            three_mf::validate_settings(&p.settings)?;
        }
        Ok(())
    }
    fn seal(&self) -> Result<(String, String)> {
        self.validate()?;
        let rng = SystemRandom::new();
        let key: [u8; 32] = ring::rand::generate(&rng)
            .map_err(|_| anyhow::anyhow!("无法生成迁移口令"))?
            .expose();
        let mut nonce = [0; 12];
        rng.fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("无法生成随机数"))?;
        let mut clear = serde_json::to_vec(self)?;
        cipher(&key)?
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(MAGIC.as_bytes()),
                &mut clear,
            )
            .map_err(|_| anyhow::anyhow!("加密失败"))?;
        let package = format!("{MAGIC}{}", B64.encode([nonce.as_slice(), &clear].concat()));
        ensure!(package.len() < 1024 * 1024, "配置超过 1 MB");
        Ok((package, B64.encode(key)))
    }
    fn open(file: &str, code: &str) -> Result<Self> {
        let error = || anyhow::anyhow!("口令错误或配置已损坏");
        let body = file
            .trim()
            .strip_prefix(MAGIC)
            .context("请选择 PrintDock 局域网迁移文件")?;
        let mut bytes = B64.decode(body).map_err(|_| error())?;
        ensure!(bytes.len() > 28, "配置不完整");
        let key = B64.decode(code.trim()).map_err(|_| error())?;
        let (prefix, data) = bytes.split_at_mut(12);
        let clear = cipher(&key)?
            .open_in_place(
                Nonce::try_assume_unique_for_key(prefix).map_err(|_| error())?,
                Aad::from(MAGIC.as_bytes()),
                data,
            )
            .map_err(|_| error())?;
        let result: Self = serde_json::from_slice(clear).map_err(|_| error())?;
        result.validate()?;
        Ok(result)
    }
}
fn cipher(key: &[u8]) -> Result<LessSafeKey> {
    Ok(LessSafeKey::new(
        UnboundKey::new(&aead::AES_256_GCM, key)
            .map_err(|_| anyhow::anyhow!("迁移口令格式不正确"))?,
    ))
}

pub fn export(home: &Path, folder: &Path) -> Result<()> {
    let db = Connection::open_with_flags(
        home.join(".local/printer-control.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut q = db.prepare(
        "SELECT id,adapter,serial,name,model,host FROM printers WHERE host<>'' ORDER BY id",
    )?;
    let mut devices = q
        .query_map([], |r| {
            Ok(Device {
                id: r.get(0)?,
                adapter: r.get(1)?,
                serial: r.get(2)?,
                name: r.get(3)?,
                model: r.get(4)?,
                host: r.get(5)?,
                key: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for d in &mut devices {
        if let Some(section) = d.section() {
            d.key = Some(secrets::export_key(home, section, &d.id)?);
        }
    }
    let mut preset_query = db.prepare("SELECT record FROM library WHERE kind='presets'")?;
    let mut presets = Vec::new();
    for value in preset_query.query_map([], |r| r.get::<_, String>(0))? {
        presets.push(serde_json::from_str(&value?)?);
    }
    let bundle = Transfer { devices, presets };
    let (encrypted, code) = bundle.seal()?;
    let sealed_key = secrets::protect(&code)?;
    fs::create_dir(folder).context("请指定全新的迁移目录")?;
    fs::write(folder.join("share-code.dpapi"), sealed_key)?;
    fs::write(folder.join("PrintDock-LAN.pdock"), encrypted)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file: String,
    code: String,
    apply: bool,
}
fn receive(s: &Shared, input: Input) -> Result<Value> {
    let bundle = Transfer::open(&input.file, &input.code)?;
    let mut db = s.db()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut add = Vec::new();
    let mut keys = Vec::new();
    for d in &bundle.devices {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM printers WHERE id=?1 OR (adapter=?2 AND serial=?3))",
            params![d.id, d.adapter, d.serial],
            |r| r.get(0),
        )?;
        if exists {
            continue;
        }
        add.push(d);
        if input.apply {
            tx.execute("INSERT INTO printers(id,adapter,serial,name,model,host,source,state,firmware_control,created_at,updated_at)
                VALUES(?1,?2,?3,?4,?5,?6,'lan','等待连接',0,?7,?7)",params![d.id,d.adapter,d.serial,d.name,d.model,d.host,now()])?;
            if let (Some(section), Some(key)) = (d.section(), &d.key) {
                keys.push((section, d.id.as_str(), key.as_str()));
            }
        }
    }
    let mut count = 0;
    for p in &bundle.presets {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM library WHERE kind='presets' AND id=?)",
            [&p.id],
            |r| r.get(0),
        )?;
        if !exists {
            count += 1;
            if input.apply {
                tx.execute(
                    "INSERT INTO library(kind,id,record) VALUES('presets',?,?)",
                    params![p.id, serde_json::to_string(p)?],
                )?;
            }
        }
    }
    let mut reconnect = 0;
    if input.apply {
        secrets::import_keys(s, &keys, tx)?;
        if !s.isolated {
            for d in &add {
                let result = match d.adapter.as_str() {
                    "bambu" => printer::start(s, &d.id),
                    "anycubic" => anycubic::start(s, &d.id),
                    _ => cloud::start_http(s, &d.id),
                };
                if result.is_err() {
                    reconnect += 1;
                }
            }
        }
    }
    Ok(
        json!({"devices":add.len(),"presets":count,"skipped":bundle.devices.len()+bundle.presets.len()-add.len()-count,
        "names":add.iter().map(|d|&d.name).collect::<Vec<_>>(),"reconnect":reconnect}),
    )
}
pub fn routes() -> Router<Shared> {
    Router::new().route(
        "/api/transfer/import",
        post(
            |State(s): State<Shared>, Json(input): Json<Input>| async move {
                let report = tokio::task::spawn_blocking(move || receive(&s, input)).await??;
                Ok::<_, crate::ApiError>(Json(report))
            },
        )
        .layer(DefaultBodyLimit::max(1100 * 1024)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_import_checks_integrity_and_never_overwrites() -> Result<()> {
        let home = tempfile::tempdir()?;
        let s = crate::AppState::init(home.path().into(), true)?;
        let serial = "FAKEPCDEVICE";
        let id =
            Uuid::new_v5(&Uuid::NAMESPACE_DNS, serial.to_ascii_lowercase().as_bytes()).to_string();
        let d = Device {
            id: id.clone(),
            adapter: "bambu".into(),
            serial: serial.into(),
            model: "Bambu Lab A1".into(),
            name: "Test Printer".into(),
            host: "192.168.10.100".into(),
            key: Some("example-code".into()),
        };
        let p = Preset {
            id: Uuid::new_v4().simple().to_string(),
            name: "Fine".into(),
            machine: "Bambu Lab A1".into(),
            material: "PLA".into(),
            nozzle: "0.4".into(),
            updated_at: now(),
            settings: json!({"wall_loops":3}),
        };
        let (file, code) = Transfer {
            devices: vec![d],
            presets: vec![p],
        }
        .seal()?;
        assert!(!file.contains("example-code"));
        assert!(Transfer::open(&file, &B64.encode([0; 32])).is_err());
        assert!(Transfer::open(&format!("{file}z"), &code).is_err());
        let run = |apply| {
            receive(
                &s,
                Input {
                    file: file.clone(),
                    code: code.clone(),
                    apply,
                },
            )
        };
        assert_eq!(run(false)?["devices"], 1);
        assert!(secrets::secret(&s, "printers", &id)?.is_none());
        let res = run(true)?;
        assert_eq!(res["presets"], 1);
        assert_eq!(
            secrets::secret(&s, "printers", &id)?,
            Some(json!("example-code"))
        );
        assert_eq!(run(true)?["skipped"], 2);
        assert!(
            !fs::read_to_string(home.path().join(".local/credentials.dpapi.json"))?
                .contains("example-code")
        );
        Ok(())
    }
}
