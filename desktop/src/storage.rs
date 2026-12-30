//! Only an entry returned by this printer can be prepared. A print consumes
//! its short-lived review ticket and never accepts a path from the browser.
use crate::{
    Api, ApiError, Shared, anycubic,
    cloud::stored,
    library,
    printer::{ams, storage as bambu},
    three_mf::{self, Filament},
    toolpath::Preview,
};
use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post},
};
use bambu::Entry;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::task::spawn_blocking;
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(600);
pub type Cache = Mutex<HashMap<String, Arc<Review>>>;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/printers/{id}/files", get(list))
        .route("/api/printers/{id}/files/{key}", get(detail))
        .route("/api/printers/{id}/files/{ticket}/toolpath", get(preview))
        .route("/api/printers/{id}/files/{ticket}/print", post(print))
}

#[derive(PartialEq, Copy, Clone)]
enum Device {
    U1,
    Bambu,
    Kx,
}
impl Device {
    fn read(s: &Shared, id: &str) -> Result<Self> {
        let (adapter, model): (String, String) = s
            .db()?
            .query_row(
                "SELECT adapter,model FROM printers WHERE id=? AND host<>''",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .context("请在本机连接设备的局域网地址")?;
        match adapter.as_str() {
            "bambu" => Ok(Self::Bambu),
            "moonraker" if model == "Snapmaker U1" => Ok(Self::U1),
            "anycubic" => Ok(Self::Kx),
            _ => bail!("该连接暂不支持机内文件"),
        }
    }
    fn entries(self, s: &Shared, id: &str) -> Result<Vec<Entry>> {
        match self {
            Self::U1 => stored::list(s, id),
            Self::Bambu => bambu::list(s, id),
            Self::Kx => anycubic::list(s, id),
        }
    }
}
fn key(id: &str, item: &Entry) -> String {
    let identity = format!("{id}\0{}\0{}\0{:?}", item.path, item.size, item.modified);
    Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.as_bytes())
        .simple()
        .to_string()
}

async fn list(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Vec<Value>>> {
    spawn_blocking(move || {
        let device = Device::read(&s, &id)?;
        let (mut files, restricted) = if device == Device::Bambu {
            bambu::directory(&s, &id)?
        } else {
            (device.entries(&s, &id)?, false)
        };
        files.sort_by_key(|f| std::cmp::Reverse(f.modified));
        Ok(Json(
            files
                .iter()
                .map(|f| {
                    json!({"name":f.path,"key":key(&id,f),"size":f.size,"modified":f.modified,
                        "list_only": restricted && f.path.starts_with("emmc/")})
                })
                .collect(),
        ))
    })
    .await?
}

#[derive(Serialize)]
pub struct Plate {
    pub number: usize,
    pub machine: String,
    pub nozzle: String,
    pub bed_type: Option<String>,
    pub layers: Option<usize>,
    pub tools: Vec<Filament>,
    #[serde(skip)]
    pub count: usize,
    pub reason: Option<String>,
}

pub struct Review {
    ticket: String,
    since: Instant,
    device: Device,
    item: Entry,
    _dir: tempfile::TempDir,
    file: PathBuf,
    sha: String,
    plates: Vec<Plate>,
}

fn prepare(s: &Shared, id: &str, selected: &str) -> Api<(Option<Review>, Value)> {
    let device = Device::read(s, id)?;
    let mut matches = device
        .entries(s, id)?
        .into_iter()
        .filter(|f| key(id, f) == selected);
    let item = matches.next().context("文件已变化，请刷新机内文件")?;
    if matches.next().is_some() || item.size == 0 || item.size > 512 * 1024 * 1024 {
        return Err(ApiError(422, "文件条目重复、为空或超过 512 MiB".into()));
    }
    let dir = tempfile::tempdir_in(s.home.join(".local"))?;
    let file = match device {
        Device::U1 => stored::fetch(s, id, &item, dir.path())?,
        Device::Bambu => bambu::download(s, id, &item, dir.path())?,
        Device::Kx => {
            let mut data = anycubic::details(s, id, &item)?;
            data["archive"] = json!(library::kx_archive(s, id, &item.path, item.size)?);
            return Ok((None, data));
        }
    };
    let sha = library::digest(&file)?;
    let mut plates = if device == Device::U1 {
        vec![stored::plate(&file)?]
    } else if item.path.to_ascii_lowercase().ends_with(".3mf") {
        three_mf::stored_plates(&file)?
    } else {
        vec![Plate {
            number: 1,
            machine: "G-code".into(),
            nozzle: "未核实".into(),
            bed_type: None,
            layers: None,
            tools: Vec::new(),
            count: 0,
            reason: Some("拓竹原始 G-code 无法校验工程和耗材映射，仅供预览".into()),
        }]
    };
    let mut details = Vec::new();
    let availability = crate::devices::Availability::read(s, &s.db()?, id)?;
    for p in &mut plates {
        let mut heads = vec![];
        let mut slots = vec![];
        if p.reason.is_none() {
            p.reason = if device == Device::Bambu && item.path.starts_with("emmc/bbl/") {
                Some("内置样例仅供预览，请从机身菜单启动".into())
            } else if availability.code != "ready" {
                Some(availability.reason.into())
            } else if device == Device::U1 {
                match stored::available(s, id) {
                    Ok(h) => {
                        heads = h;
                        None
                    }
                    Err(e) => Some(e.to_string()),
                }
            } else {
                match ams::options(s, id, &p.machine, &p.nozzle, &p.tools) {
                    Ok(a) => {
                        slots = a;
                        None
                    }
                    Err(e) => Some(e.to_string()),
                }
            }
        }
        let mut data = json!(p);
        data["availability"] = json!(availability.code);
        data["manual_check_id"] = json!(availability.manual_check_id);
        if p.reason.is_none() {
            data["reason"] = json!("")
        }
        data["heads"] = json!(heads);
        data["slots"] = json!(slots);
        details.push(data);
    }
    let ticket = Uuid::new_v4().simple().to_string();
    let body = json!({"ticket":ticket,"name":item.path,"plates":details});
    Ok((
        Some(Review {
            ticket,
            since: Instant::now(),
            device,
            item,
            _dir: dir,
            file,
            sha,
            plates,
        }),
        body,
    ))
}

async fn detail(
    State(s): State<Shared>,
    Path((id, selected)): Path<(String, String)>,
) -> Api<Json<Value>> {
    let state = s.clone();
    let printer = id.clone();
    let (review, body) = spawn_blocking(move || prepare(&state, &printer, &selected)).await??;
    let Some(review) = review else {
        return Ok(Json(body));
    };
    let ticket = review.ticket.clone();
    s.storage
        .lock()
        .unwrap()
        .insert(id.clone(), Arc::new(review));
    let weak = Arc::downgrade(&s);
    tokio::spawn(async move {
        tokio::time::sleep(TTL).await;
        if let Some(state) = weak.upgrade() {
            let mut cache = state.storage.lock().unwrap();
            if cache.get(&id).is_some_and(|r| r.ticket == ticket) {
                cache.remove(&id);
            }
        }
    });
    Ok(Json(body))
}

fn lookup(s: &Shared, id: &str, ticket: &str, consume: bool) -> Api<Arc<Review>> {
    let mut cache = s.storage.lock().unwrap();
    let review = cache
        .get(id)
        .filter(|r| r.ticket == ticket && r.since.elapsed() < TTL)
        .cloned()
        .ok_or_else(|| ApiError(409, "文件选择已过期或已提交，请重新选择".into()))?;
    if consume {
        cache.remove(id);
    }
    Ok(review)
}

#[derive(Deserialize)]
struct Selection {
    plate: usize,
}
async fn preview(
    State(s): State<Shared>,
    Path((id, ticket)): Path<(String, String)>,
    Query(q): Query<Selection>,
    headers: HeaderMap,
) -> Api<Response> {
    let r = lookup(&s, &id, &ticket, false)?;
    spawn_blocking(move || {
        if !r.plates.iter().any(|p| p.number == q.plate) {
            return Err(ApiError(422, "请选择有效盘号".into()));
        }
        Preview::open(&r.file, Some(q.plate), "storage", r.item.path.clone())?
            .response(json!({"review":true,"plate":q.plate}), headers)
    })
    .await?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Print {
    confirm: bool,
    plate: usize,
    slots: Vec<ams::Selection>,
    tool_map: Vec<usize>,
}

async fn print(
    State(s): State<Shared>,
    Path((id, ticket)): Path<(String, String)>,
    Json(body): Json<Print>,
) -> Api<Json<Value>> {
    if !body.confirm {
        return Err(ApiError(422, "请先核对打印条件并确认".into()));
    }
    let r = lookup(&s, &id, &ticket, true)?;
    spawn_blocking(move || dispatch(&s, &id, &r, body)).await?
}

fn dispatch(s: &Shared, id: &str, r: &Review, body: Print) -> Api<Json<Value>> {
    let p = r
        .plates
        .iter()
        .find(|p| p.number == body.plate)
        .context("请选择有效盘号")?;
    if let Some(reason) = &p.reason {
        return Err(ApiError(409, reason.clone()));
    }
    let u1 = r.device == Device::U1;
    if Device::read(s, id)? != r.device
        || (u1 && !body.slots.is_empty())
        || (!u1 && !body.tool_map.is_empty())
    {
        return Err(ApiError(409, "目标设备或耗材映射不匹配".into()));
    }
    let mut db = s.db()?;
    let job = json!({"id":r.ticket,"name":r.item.path,"plate":p.number,"storage":true,"created_at":crate::now(),
        "machine":p.machine,"nozzle":p.nozzle,"u1":u1,"bed_type":p.bed_type,"tool_map":body.tool_map,"sha256":r.sha});
    let plan = ams::Plan {
        tools: p.tools.clone(),
        count: p.count,
        selected: body.slots,
    };
    if !u1 {
        plan.validate(s, id, &p.machine, &p.nozzle)?;
    }
    library::claim_storage(s, &mut db, job, id, &plan.selected)?;
    let sent = if u1 {
        stored::print(s, id, &r.item, &r.sha, &body.tool_map)
    } else {
        bambu::start(
            s, id, &r.item, p.number, &p.machine, &p.nozzle, &plan, &r.ticket, &r.sha,
        )
    };
    library::record_dispatch(&mut db, &r.ticket, sent)
}

#[test]
fn file_keys_bind_printer_name_size_and_timestamp() {
    let mut f = Entry {
        path: "子目录/盘 1.gcode".into(),
        size: 5,
        modified: Some(1),
    };
    let initial = key("a", &f);
    assert_ne!(initial, key("b", &f));
    f.modified = None;
    assert_ne!(initial, key("a", &f));
    f.modified = Some(1);
    f.size = 6;
    assert_ne!(initial, key("a", &f));
    f.size = 5;
    f.path = "盘 1.gcode".into();
    assert_ne!(initial, key("a", &f));
}
