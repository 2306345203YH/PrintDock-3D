#![windows_subsystem = "windows"]
mod anycubic;
mod bed;
mod cloud;
mod devices;
mod library;
mod mobile;
mod printer;
mod secrets;
mod shell;
mod storage;
mod three_mf;
mod toolpath;
mod transfer;
mod tunnel;
mod web;

use anyhow::{Context, Result, ensure};
use axum::response::{IntoResponse, Response};
use devices::bind;
use rusqlite::Connection;
use secrets::{secret, set_secret};
use serde::Deserialize;
use serde_json::json;
use std::{
    env, fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

type Shared = Arc<AppState>;
pub struct AppState {
    pub home: PathBuf,
    pub links: printer::Links,
    pub cloud: cloud::Cloud,
    isolated: bool,
    candidates: Mutex<devices::Candidates>,
    building: Mutex<()>,
    previews: toolpath::Cache,
    beds: bed::Monitor,
    kx: anycubic::Kx,
    mobile: mobile::Access,
    storage: storage::Cache,
    remote: Option<Remote>,
}

#[derive(Deserialize)]
struct Remote {
    address: std::net::Ipv4Addr,
    ssh: std::net::Ipv4Addr,
    proxy: String,
    password: String,
}

impl AppState {
    pub fn db(&self) -> Result<Connection> {
        let db = Connection::open(self.home.join(".local/printer-control.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(15))?;
        Ok(db)
    }

    fn init(home: PathBuf, isolated: bool) -> Result<Shared> {
        fs::create_dir_all(home.join(".local/library"))?;
        let config = home.join(".local/remote/config.json");
        let remote = if !isolated && config.try_exists()? {
            let mut remote: Remote = serde_json::from_slice(&fs::read(config)?)?;
            remote.proxy = secrets::decrypt(&remote.proxy)?;
            ensure!(
                remote.proxy.len() == 64 && remote.proxy.bytes().all(|c| c.is_ascii_hexdigit()),
                "远程配置密钥无效"
            );
            Some(remote)
        } else {
            None
        };
        let state = Arc::new(Self {
            home,
            isolated,
            remote,
            links: Default::default(),
            cloud: Default::default(),
            candidates: Default::default(),
            building: Mutex::new(()),
            previews: Default::default(),
            beds: Default::default(),
            kx: Default::default(),
            mobile: Default::default(),
            storage: Default::default(),
        });
        let db = state.db()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let mut q = db.prepare("SELECT id,adapter FROM printers")?;
        let devices = q
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, adapter) in devices {
            let started = if adapter == "bambu" {
                printer::start(&state, &id)
            } else if adapter == "anycubic" {
                anycubic::start(&state, &id)
            } else {
                cloud::start_http(&state, &id)
            };
            if started.is_err() {
                db.execute("UPDATE printers SET connection_error='启动连接失败，请检查凭据与主机设置' WHERE id=?",[id])?;
            }
        }
        Ok(state)
    }
}

pub fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub type Api<T> = Result<T, ApiError>;
#[derive(Debug)]
pub struct ApiError(pub u16, pub String);
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(value: E) -> Self {
        let err = value.into();
        if err.is::<rusqlite::Error>()
            || err.is::<std::io::Error>()
            || err.is::<tokio::task::JoinError>()
        {
            return Self(
                500,
                "本机操作失败，请检查文件权限、设备连接或磁盘空间".into(),
            );
        }
        Self(422, err.to_string())
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            axum::http::StatusCode::from_u16(self.0).expect("valid status"),
            axum::Json(json!({"detail":self.1})),
        )
            .into_response()
    }
}

fn run() -> Result<()> {
    let headless = env::args().any(|a| a == "--server");
    let custom = env::var_os("PRINTDOCK_TEST_HOME");
    let home = match &custom {
        Some(dir) => PathBuf::from(dir),
        None => env::current_exe()?
            .parent()
            .context("程序位置不可用")?
            .to_owned(),
    };
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--export-lan")) {
        let dir = env::args_os()
            .nth(2)
            .context("请指定一个新的配置导出目录")?;
        return transfer::export(&home, &PathBuf::from(dir));
    }
    let port = if custom.is_some() { 18765 } else { 8765 };
    let local = match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(_) if !headless && shell::restore() => return Ok(()),
        Err(e) => return Err(e).context(format!("端口 {port} 已占用，请检查是否已启动旧版服务")),
    };
    let state = AppState::init(home, custom.is_some())?;
    let rt = tokio::runtime::Runtime::new()?;
    let _enter = rt.enter();
    web::serve(local, &state, false)?;
    if !state.isolated {
        bed::watch(&state);
    }
    if state.remote.is_some() {
        web::serve(
            std::net::TcpListener::bind(("127.0.0.1", 8766))?,
            &state,
            true,
        )?;
        tunnel::supervise(state.clone());
    }
    if headless {
        std::thread::park();
    } else {
        shell::open(state, port)?;
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let message = format!("PrintDock 启动失败\n{error:#}");
        if env::args().any(|a| a == "--server") {
            eprintln!("{message}");
        } else {
            shell::message(&message);
        }
        std::process::exit(1);
    }
}
