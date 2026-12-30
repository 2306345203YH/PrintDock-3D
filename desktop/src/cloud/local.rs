mod camera;
mod u1;
pub use camera::{camera_frame, with_light};
pub use u1::{send_u1, stored, u1_ready};

use super::{
    Api, Client, Context, Duration, HeaderMap, Json, Policy, Result, Shared, State, Uuid, Value,
    blocking, err, json, mpsc, now, params, secret, set_secret,
};
use anyhow::{bail, ensure};
use reqwest::{Url, header::HeaderValue};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    net::{IpAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Instant,
};

#[derive(Deserialize)]
pub(super) struct HttpIn {
    adapter: String,
    base_url: String,
    name: Option<String>,
    model: Option<String>,
    #[serde(default)]
    api_key: String,
}

fn local(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v) => {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || matches!(v.octets(), [100, 64..=127, _, _])
        }
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

struct Link {
    id: Uuid,
    base: String,
    adapter: &'static str,
    u1: bool,
    http: Client,
    address: std::net::SocketAddr,
    api_key: Option<HeaderValue>,
}

impl Link {
    fn new(adapter: &str, raw: &str, key: &str, model: &str) -> Result<Self> {
        let adapter = match adapter {
            "octoprint" => "OctoPrint",
            "moonraker" => "Moonraker",
            _ => bail!("请选择 OctoPrint 或 Moonraker。"),
        };
        let raw = raw.trim().trim_end_matches('/');
        ensure!(
            !raw.contains(['\\', '@']) && !raw.contains(char::is_whitespace),
            "地址不能包含账号、密码或空白。"
        );
        let url = if raw.contains("://") {
            Url::parse(raw)
        } else {
            Url::parse(&format!("http://{raw}"))
        }
        .context("请填写本地 HTTP 或 HTTPS 地址。")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.query().is_none()
                && url.fragment().is_none(),
            "请填写本地 HTTP 或 HTTPS 地址，不含查询参数。"
        );
        let host = url
            .host_str()
            .context("缺少本地服务地址。")?
            .trim_matches(['[', ']']);
        let port = url
            .port_or_known_default()
            .filter(|p| *p != 0)
            .context("端口无效。")?;
        ensure!(
            host.parse::<IpAddr>().is_ok() || host == "localhost" || host.ends_with(".local"),
            "请填写局域网 IP、localhost 或 .local 域名。"
        );
        let addrs: Vec<_> = (host, port)
            .to_socket_addrs()
            .context("无法解析本地服务地址。")?
            .collect();
        ensure!(
            !addrs.is_empty() && addrs.iter().all(|addr| local(addr.ip())),
            "仅允许连接本机或局域网地址。"
        );
        let u1 = adapter == "Moonraker" && model.trim().eq_ignore_ascii_case("Snapmaker U1");
        let mut headers = HeaderMap::new();
        if !key.is_empty() {
            ensure!(key.len() <= 300, "API Key 超过长度限制。");
            let mut value = HeaderValue::from_str(key).context("API Key 格式无效。")?;
            value.set_sensitive(true);
            headers.insert("x-api-key", value);
        }
        let api_key = headers.get("x-api-key").cloned();
        // Pin the validated answers. Never forward API keys to proxies or redirects.
        let http = Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(Policy::none())
            .timeout(Duration::from_secs(6))
            .resolve_to_addrs(host, if u1 { &addrs[..1] } else { &addrs })
            .default_headers(headers)
            .build()
            .context("本地 API 客户端初始化失败。")?;
        let identity = format!("{}:{host}:{port}", adapter.to_ascii_lowercase());
        Ok(Self {
            id: Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.as_bytes()),
            base: url.as_str().trim_end_matches('/').to_owned(),
            adapter,
            u1,
            address: addrs[0],
            api_key,
            http,
        })
    }

    fn load(s: &Shared, id: &str) -> Result<Self> {
        let (adapter, base, model): (String, String, String) = s.db()?.query_row(
            "SELECT adapter,host,model FROM printers WHERE id=?",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let key = secret(s, "adapter_keys", id)?.context("本地 API 配置缺失，请重新登记。")?;
        let link = Self::new(
            &adapter,
            &base,
            key.as_str().context("API Key 格式无效。")?,
            &model,
        )?;
        ensure!(
            link.id.to_string() == id,
            "本地 API 地址与设备记录不匹配，请重新登记。"
        );
        Ok(link)
    }

    fn get(&self, path: &str) -> Result<Value> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .send()
            .context("本地打印机 API 连接失败。")?;
        ensure!(
            response.status().is_success(),
            "{} 返回 HTTP {}",
            self.adapter,
            response.status().as_u16()
        );
        serde_json::from_reader(std::io::BufReader::new(response.take(2 * 1024 * 1024)))
            .context("无法识别本地打印机 API 响应。")
    }

    fn poll(&self) -> Result<Status> {
        if self.adapter == "OctoPrint" {
            Status::octoprint(&self.get("/api/printer")?, &self.get("/api/job")?)
        } else if self.u1 {
            Status::u1(&self.get(concat!(
                "/printer/objects/query?print_stats&virtual_sdcard&heater_bed",
                "&machine_state_manager&webhooks=state&pause_resume=is_paused&toolhead=extruder&gcode_move=gcode_position",
                "&extruder&extruder1&extruder2&extruder3"
            ))?)
        } else {
            Status::moonraker(
                &self
                    .get("/printer/objects/query?print_stats&virtual_sdcard&extruder&heater_bed")?,
            )
        }
    }

    fn current_file(&self) -> Result<PrintFile> {
        let path = if self.adapter == "OctoPrint" {
            "/api/job"
        } else {
            "/printer/objects/query?print_stats=filename&virtual_sdcard=file_position,file_size"
        };
        PrintFile::parse(self, &self.get(path)?)
    }
}

const FILE_LIMIT: u64 = 512 * 1024 * 1024;

struct PrintFile {
    url: Url,
    name: String,
    key: Uuid,
    size: Option<u64>,
    position: Option<u64>,
}

impl PrintFile {
    fn parse(link: &Link, data: &Value) -> Result<Self> {
        let (root, path, size, position, modified) = if link.adapter == "OctoPrint" {
            let file = &data["job"]["file"];
            ensure!(
                file["origin"] == "local",
                "仅支持 OctoPrint 当前选择的本地 G-code 文件。"
            );
            (
                "downloads/files/local",
                &file["path"],
                &file["size"],
                &data["progress"]["filepos"],
                file["date"].as_u64(),
            )
        } else {
            let p = &data["result"]["status"];
            let sd = &p["virtual_sdcard"];
            (
                "server/files/gcodes",
                &p["print_stats"]["filename"],
                &sd["file_size"],
                &sd["file_position"],
                None,
            )
        };
        let path = path
            .as_str()
            .filter(|s| !s.is_empty())
            .context("打印机没有可读取的当前文件。")?;
        ensure!(
            path.len() <= 4096
                && !path.contains(['\\', ':', '?', '#'])
                && !path.contains(char::is_control)
                && path.split('/').all(|s| !matches!(s, "" | "." | ".."))
                && !path
                    .as_bytes()
                    .windows(3)
                    .any(|s| s[0] == b'%' && s[1].is_ascii_hexdigit() && s[2].is_ascii_hexdigit()),
            "打印机返回的文件路径无效。"
        );
        let name = path.rsplit('/').next().context("缺少文件名。")?;
        let extension = name.rsplit_once('.').map(|(_, s)| s.to_ascii_lowercase());
        ensure!(
            matches!(extension.as_deref(), Some("gcode" | "gco" | "gc" | "g")),
            "当前文件不是可直接读取的 G-code。"
        );
        let size = size.as_u64().filter(|n| *n > 0);
        let position = position
            .as_u64()
            .filter(|&n| size.is_none_or(|size| n <= size));
        // Append untrusted path segments only. Never follow device-supplied URLs.
        let mut url = Url::parse(&link.base)?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("打印机地址无效。"))?
            .pop_if_empty()
            .extend(root.split('/'))
            .extend(path.split('/'));
        let key = Uuid::new_v5(
            &link.id,
            format!("{path}\0{size:?}\0{modified:?}").as_bytes(),
        );
        Ok(Self {
            url,
            name: name.to_owned(),
            key,
            size,
            position,
        })
    }

    fn public(&self) -> Value {
        json!({"name":self.name,"key":self.key.to_string(),"plate":null,"position":self.position})
    }
}

pub fn task(s: &Shared, id: &str) -> Result<Value> {
    Ok(Link::load(s, id)?.current_file()?.public())
}

pub fn print_file(s: &Shared, id: &str, work: &Path) -> Result<PathBuf> {
    let link = Link::load(s, id)?;
    let file = link.current_file()?;
    let path = download(&link, &file, work)?;
    ensure!(
        link.current_file()?.key == file.key,
        "下载期间打印任务已改变，请刷新后重试。"
    );
    Ok(path)
}

fn download(link: &Link, file: &PrintFile, work: &Path) -> Result<PathBuf> {
    ensure!(
        file.size.is_none_or(|n| n <= FILE_LIMIT),
        "G-code 超过 512 MiB。"
    );
    let response = link
        .http
        .get(file.url.clone())
        .header("Accept-Encoding", "identity")
        .timeout(Duration::from_secs(120))
        .send()
        .context("无法下载打印机当前文件。")?;
    ensure!(
        response.status().as_u16() == 200,
        "打印机文件不可用（HTTP {}）。",
        response.status().as_u16()
    );
    let length = response.content_length();
    ensure!(
        length.is_none_or(|n| n <= FILE_LIMIT),
        "G-code 超过 512 MiB。"
    );
    let mut out = tempfile::Builder::new()
        .prefix("print-")
        .suffix(".gcode")
        .tempfile_in(work)?;
    let size = copy_gcode(response, out.as_file_mut())?;
    ensure!(
        length.is_none_or(|n| n == size) && file.size.is_none_or(|n| n == size),
        "文件长度与打印任务不一致。"
    );
    let (_, path) = out.keep()?;
    Ok(path)
}

fn copy_gcode(mut source: impl Read, mut out: impl Write) -> Result<u64> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    let mut started = false;
    loop {
        let n = source.read(&mut buf).context("打印文件下载中断。")?;
        ensure!(Instant::now() < deadline, "打印文件下载超时。");
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= FILE_LIMIT, "G-code 超过 512 MiB。");
        ensure!(!buf[..n].contains(&0), "打印机未返回文本 G-code。");
        if !started && let Some(first) = buf[..n].iter().find(|b| !b.is_ascii_whitespace()) {
            ensure!(
                !matches!(first, b'<' | b'{' | b'['),
                "打印机未返回文本 G-code。"
            );
            started = true;
        }
        out.write_all(&buf[..n])?;
    }
    ensure!(started, "打印机返回了空文件。");
    Ok(total)
}

pub(super) async fn add(State(s): State<Shared>, Json(input): Json<HttpIn>) -> Api<Json<Value>> {
    blocking(move || {
        let link=Link::new(&input.adapter,&input.base_url,&input.api_key,input.model.as_deref().unwrap_or(&input.adapter)).map_err(|e| err(400,&e.to_string()))?;
        let id=link.id.to_string();
        let serial=format!("local-{}",&link.id.simple().to_string()[..12]);
        let name=input.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(link.adapter);
        let model=input.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(link.adapter);
        let mut db=s.db()?;
        let tx=db.transaction()?;
        tx.execute("INSERT INTO printers(id,serial,name,model,adapter,host,state,created_at,updated_at)
            VALUES (?1,?2,?3,?4,?5,?6,'正在连接',?7,?7)
            ON CONFLICT(id) DO UPDATE SET name=excluded.name,model=excluded.model,host=excluded.host,state=excluded.state,
                online=0,mqtt_connected=0,connection_error='',progress=0,nozzle_temp=NULL,nozzle_target=NULL,bed_temp=NULL,bed_target=NULL,
                current_layer=0,total_layers=0,payload_json='{}',firmware_control=0,
                last_seen=NULL,updated_at=excluded.updated_at",params![id,serial,name,model,input.adapter,link.base,now()])?;
        set_secret(&s,"adapter_keys",&id,Some(json!(input.api_key)))?;
        tx.commit()?;
        start_http(&s,&id)?;
        Ok(Json(json!({"ok":true,"id":id,"message":"已登记本地 API，正在读取状态。"})))
    }).await
}

struct Status {
    state: &'static str,
    filename: Option<String>,
    control: bool,
    layers: (Option<i64>, Option<i64>),
    payload: Value,
    progress: Option<f64>,
    nozzle: Option<f64>,
    target: Option<f64>,
    bed: Option<f64>,
    bed_target: Option<f64>,
}

impl Status {
    fn octoprint(p: &Value, job: &Value) -> Result<Self> {
        let flags = &p["state"]["flags"];
        ensure!(
            flags.is_object() && job["progress"].is_object(),
            "OctoPrint 状态信息缺失。"
        );
        let state = if flags["error"] == true || flags["closedOrError"] == true {
            "failed"
        } else if flags["paused"] == true {
            "paused"
        } else if flags["printing"] == true {
            "running"
        } else if flags["operational"] == true {
            "idle"
        } else {
            "unknown"
        };
        let tool = &p["temperature"]["tool0"];
        let bed = &p["temperature"]["bed"];
        Ok(Self {
            state,
            filename: None,
            control: true,
            layers: (None, None),
            payload: json!({}),
            progress: job["progress"]["completion"].as_f64(),
            nozzle: tool["actual"].as_f64(),
            target: tool["target"].as_f64(),
            bed: bed["actual"].as_f64(),
            bed_target: bed["target"].as_f64(),
        })
    }
    fn moonraker(data: &Value) -> Result<Self> {
        let p = &data["result"]["status"];
        let state = match p["print_stats"]["state"]
            .as_str()
            .context("Moonraker 未返回打印状态。")?
        {
            "printing" => "running",
            "paused" => "paused",
            "standby" => "idle",
            "complete" => "finish",
            "error" => "failed",
            "cancelled" => "已取消",
            _ => "unknown",
        };
        let tool = &p["extruder"];
        let bed = &p["heater_bed"];
        let layers = &p["print_stats"]["info"];
        Ok(Self {
            state,
            filename: None,
            control: true,
            layers: (
                layers["current_layer"].as_i64(),
                layers["total_layer"].as_i64(),
            ),
            payload: json!({}),
            progress: p["virtual_sdcard"]["progress"].as_f64().map(|v| v * 100.0),
            nozzle: tool["temperature"].as_f64(),
            target: tool["target"].as_f64(),
            bed: bed["temperature"].as_f64(),
            bed_target: bed["target"].as_f64(),
        })
    }

    fn u1(data: &Value) -> Result<Self> {
        let mut status = Self::moonraker(data)?;
        let p = &data["result"]["status"];
        let names = ["extruder", "extruder1", "extruder2", "extruder3"];
        let active = names
            .iter()
            .position(|name| p["toolhead"]["extruder"] == *name);
        let tools = names.map(|name| {
            json!({
                "temperature":p[name]["temperature"].as_f64(),"target":p[name]["target"].as_f64()
            })
        });
        status.nozzle = active.and_then(|i| tools[i]["temperature"].as_f64());
        status.target = active.and_then(|i| tools[i]["target"].as_f64());
        // At the U1's Z200 park position only the rear corner of the bed is in frame.
        let low_bed = p["gcode_move"]["gcode_position"][2]
            .as_f64()
            .is_some_and(|z| z >= 200.);
        status.payload =
            json!({"active_tool":active,"tools":tools,"idle_safe":u1::idle(p),"low_bed":low_bed});

        // U1 retains the last job state while calibrating, loading filament or upgrading.
        let machine = &p["machine_state_manager"];
        let main = machine["main_state"].as_u64();
        let action = machine["action_code"].as_u64();
        let ready = p["webhooks"]["state"] == "ready";
        let paused = p["pause_resume"]["is_paused"].as_bool();
        let exception = &p["print_stats"]["exception"];
        status.control = ready
            && main == Some(1)
            && action == Some(0)
            && active.is_some()
            && (exception.is_null() || exception.as_object().is_some_and(|e| e.is_empty()))
            && matches!(
                (status.state, paused),
                ("running", Some(false)) | ("paused", Some(true))
            );
        status.state = match main {
            Some(7) => "failed",
            _ if !ready => "未就绪",
            Some(0) if action == Some(0) && !matches!(status.state, "running" | "paused") => {
                status.state
            }
            Some(1) if matches!(status.state, "running" | "paused" | "failed") => status.state,
            Some(1) => "prepare",
            Some(2 | 4 | 5 | 8 | 12..=14) => "正在校准",
            Some(3) => "正在调平",
            Some(6) => "固件升级",
            Some(9..=11) => "正在换料",
            _ => "unknown",
        };
        status.filename = p["print_stats"]["filename"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        Ok(status)
    }
}

fn record(s: &Shared, id: &str, result: Result<Status>) -> Result<()> {
    let db = s.db()?;
    match result {
        Ok(status) => {
            s.beds.observe(id, status.state, true);
            db.execute("UPDATE printers SET online=1,mqtt_connected=1,firmware_control=?9,connection_error='',
            state=?1,progress=coalesce(?2,progress),nozzle_temp=?3,nozzle_target=?4,bed_temp=?5,bed_target=?6,
            current_layer=coalesce(?10,0),total_layers=coalesce(?11,0),payload_json=?12,
            last_seen=?7,updated_at=?7 WHERE id=?8",params![status.state,status.progress,status.nozzle,status.target,status.bed,status.bed_target,now(),id,
                status.control,status.layers.0,status.layers.1,status.payload.to_string()])?;
            if let Some(name) = &status.filename {
                let state = if status.state == "已取消" {
                    "cancelled"
                } else {
                    status.state
                };
                crate::library::report_u1(s, name, id, state, u1::job_id(name))?;
            }
        }
        Err(error) => {
            s.beds.invalidate(id);
            db.execute(
                "UPDATE printers SET online=0,mqtt_connected=0,firmware_control=0,state='连接失败',
            nozzle_temp=NULL,nozzle_target=NULL,bed_temp=NULL,bed_target=NULL,payload_json='{}',
            connection_error=?,updated_at=? WHERE id=?",
                params![error.to_string(), now(), id],
            )?;
        }
    };
    Ok(())
}

pub fn start_http(s: &Shared, id: &str) -> Result<()> {
    s.beds.invalidate(id);
    let (tx, rx) = mpsc::channel();
    let weak = Arc::downgrade(s);
    let key = id.to_owned();
    let mut polls = s.cloud.polls.lock().unwrap();
    thread::Builder::new()
        .name("printer-http".into())
        .spawn(move || {
            let mut link = None;
            while let Some(state) = weak.upgrade() {
                let result = (|| {
                    if link.is_none() {
                        link = Some(Link::load(&state, &key)?);
                    }
                    link.as_ref().unwrap().poll()
                })();
                if result.is_err() {
                    link = None;
                }
                {
                    let _guard = state.cloud.polls.lock().unwrap();
                    if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        break;
                    }
                    if let Err(e) = record(&state, &key, result) {
                        eprintln!("无法保存本地 API 状态：{e}");
                    }
                }
                drop(state);
                if !matches!(
                    rx.recv_timeout(Duration::from_secs(5)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
        })?;
    polls.insert(id.to_owned(), tx);
    Ok(())
}

pub fn stop_http(s: &Shared, id: &str) {
    s.cloud.polls.lock().unwrap().remove(id);
}

pub fn command(s: &Shared, id: &str, cmd: &str) -> Result<()> {
    ensure!(
        matches!(cmd, "pause" | "resume" | "stop"),
        "不支持的控制命令。"
    );
    let link = Link::load(s, id)?;
    let status = link.poll()?;
    ensure!(
        status.control
            && matches!(
                (status.state, cmd),
                ("running", "pause" | "stop") | ("paused", "resume" | "stop")
            ),
        "当前状态不适合执行该命令。"
    );
    let request = if link.adapter == "OctoPrint" {
        let body = if cmd == "stop" {
            json!({"command":"cancel"})
        } else {
            json!({"command":"pause","action":cmd})
        };
        link.http.post(format!("{}/api/job", link.base)).json(&body)
    } else {
        let action = if cmd == "stop" { "cancel" } else { cmd };
        link.http
            .post(format!("{}/printer/print/{action}", link.base))
    };
    let response = request
        .send()
        .context("未能确认控制命令，请先核对设备当前状态。")?;
    ensure!(
        response.status().is_success(),
        "控制命令未被接受（HTTP {}）。",
        response.status().as_u16()
    );
    if link.u1 {
        let reply: Value = serde_json::from_reader(response.take(65536))
            .context("未能确认 U1 回执，请先核对设备状态。")?;
        ensure!(
            reply["result"] == "ok" && reply["error"].is_null(),
            "未收到 U1 成功回执，请先核对设备状态。"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_file_preserves_relative_path_without_exposing_it() {
        let link = Link::new("moonraker", "192.168.1.20:7125/print", "", "Snapmaker U1").unwrap();
        let mut data = json!({"result":{"status":{"print_stats":{"filename":"private dir/Test 50%.gcode","state":"complete"},
            "virtual_sdcard":{"file_position":88,"file_size":88}}}});
        let file = PrintFile::parse(&link, &data).unwrap();
        assert_eq!(
            file.url.path(),
            "/print/server/files/gcodes/private%20dir/Test%2050%25.gcode"
        );
        assert_eq!(file.public()["name"], "Test 50%.gcode");
        assert_eq!(file.public()["position"], 88);
        assert!(!file.public().to_string().contains("private"));
        data["result"]["status"]["virtual_sdcard"]["file_position"] = json!(12);
        assert_eq!(PrintFile::parse(&link, &data).unwrap().key, file.key);
        for bad in [
            "../test.gcode",
            "x/../test.gcode",
            "x/%2e%2e/test.gcode",
            "x//file.gcode",
            "/abs.gcode",
            "file.gcode?key=private",
            "https://host/path.gcode",
            "C:\\test.gcode",
            "test.gcode.3mf",
            "",
        ] {
            data["result"]["status"]["print_stats"]["filename"] = json!(bad);
            assert!(PrintFile::parse(&link, &data).is_err());
        }
    }

    #[test]
    fn octoprint_requires_local_file_and_download_rejects_error_bodies() {
        let link = Link::new("octoprint", "192.168.1.22:5000", "", "OctoPrint").unwrap();
        let mut job = json!({"job":{"file":{"path":"folder/Test.gcode","origin":"local","date":100,"size":5}}});
        let file = PrintFile::parse(&link, &job).unwrap();
        assert_eq!(file.url.path(), "/downloads/files/local/folder/Test.gcode");
        assert!(file.public()["position"].is_null());
        job["job"]["file"]["origin"] = json!("sdcard");
        assert!(PrintFile::parse(&link, &job).is_err());
        let mut bytes = Vec::new();
        assert_eq!(copy_gcode(&b"G0 X1"[..], &mut bytes).unwrap(), 5);
        assert_eq!(bytes, b"G0 X1");
        for bad in ["", "  <html>", "{\"error\":1}", "PK\0file"] {
            assert!(copy_gcode(bad.as_bytes(), std::io::sink()).is_err());
        }
    }
    #[test]
    fn local_endpoints_only() {
        for url in [
            "https://printer.test",
            "192.168.0.1?key=123",
            "file:///C:/secret",
            "100.128.0.1",
            "https://user:password@192.168.0.1/",
            "https://[2001:db8::1]",
            "8.8.8.8",
            "172.32.1.1",
        ] {
            assert!(Link::new("octoprint", url, "", "OctoPrint").is_err());
        }
        let v = Link::new("octoprint", "192.168.1.22:5000/octo/", "", "OctoPrint").unwrap();
        assert_eq!(v.base, "http://192.168.1.22:5000/octo");
        assert_eq!(
            v.id,
            Uuid::new_v5(&Uuid::NAMESPACE_URL, b"octoprint:192.168.1.22:5000")
        );
        assert!(Link::new("moonraker", "https://[fd00::1]", "", "Moonraker").is_ok());
        assert!(Link::new("moonraker", "100.64.0.1", "", "Moonraker").is_ok());
    }

    #[test]
    fn octoprint_flags_and_moonraker_temperatures() {
        let octo = Status::octoprint(
            &json!({"state":{"flags":{"printing":true,"operational":true}},
            "temperature":{"tool0":{"actual":213,"target":215}}}),
            &json!({"progress":{"completion":23.5}}),
        )
        .unwrap();
        assert_eq!(octo.state, "running");
        assert_eq!(octo.progress, Some(23.5));
        assert_eq!(octo.nozzle, Some(213.0));
        let moon=Status::moonraker(&json!({"result":{"status":{"print_stats":{"state":"paused"},
            "virtual_sdcard":{"progress":0.37},"extruder":{"temperature":110},"heater_bed":{"target":55}}}})).unwrap();
        assert_eq!(moon.progress, Some(37.0));
        assert_eq!(moon.state, "paused");
        assert_eq!(moon.nozzle, Some(110.0));
        assert_eq!(moon.bed_target, Some(55.0));
        assert!(Status::moonraker(&json!({"error":"offline"})).is_err());
    }

    fn u1_snapshot() -> Value {
        json!({"result":{"status":{
            "print_stats":{"state":"complete","info":{"current_layer":44,"total_layer":44},"exception":{}},
            "machine_state_manager":{"main_state":0,"action_code":0},
            "webhooks":{"state":"ready"},"pause_resume":{"is_paused":false},
            "toolhead":{"extruder":"extruder3"},"extruder":{"temperature":31,"target":0},
            "extruder1":{"temperature":32},"extruder2":{"temperature":33},
            "extruder3":{"temperature":210.5,"target":215}
        }}})
    }

    #[test]
    fn u1_lowered_plate_is_out_of_camera_view() -> Result<()> {
        let mut data = u1_snapshot();
        for (z, low) in [(200., true), (235., true), (0.2, false)] {
            data["result"]["status"]["gcode_move"] = json!({"gcode_position":[5,5,z,5]});
            assert_eq!(Status::u1(&data)?.payload["low_bed"], low);
        }
        Ok(())
    }

    #[test]
    fn u1_keeps_moonraker_id_and_uses_selected_tool() {
        let existing = Link::new("moonraker", "192.168.1.2", "", "Moonraker").unwrap();
        let u1 = Link::new("moonraker", "192.168.1.2:80", "", "Snapmaker U1").unwrap();
        assert_eq!(existing.id, u1.id);
        assert!(u1.u1 && !existing.u1);
        let mut data = u1_snapshot();
        let status = Status::u1(&data).unwrap();
        assert_eq!(status.state, "finish");
        assert!(!status.control);
        assert_eq!(status.layers, (Some(44), Some(44)));
        assert_eq!((status.nozzle, status.target), (Some(210.5), Some(215.0)));
        assert_eq!(status.payload["active_tool"], 3);
        assert_eq!(status.payload["tools"].as_array().unwrap().len(), 4);
        assert!(status.payload["tools"][1]["target"].is_null());
        data["result"]["status"]["toolhead"] = Value::Null;
        let status = Status::u1(&data).unwrap();
        assert!(status.nozzle.is_none() && status.payload["active_tool"].is_null());
    }

    #[test]
    fn u1_requires_consistent_job_and_machine_state() {
        let mut data = u1_snapshot();
        data["result"]["status"]["machine_state_manager"]["main_state"] = json!(3);
        assert_eq!(Status::u1(&data).unwrap().state, "正在调平");
        data["result"]["status"]["machine_state_manager"]["main_state"] = json!(1);
        data["result"]["status"]["print_stats"]["state"] = json!("printing");
        assert!(Status::u1(&data).unwrap().control);
        data["result"]["status"]["print_stats"]["state"] = json!("paused");
        assert!(!Status::u1(&data).unwrap().control);
        data["result"]["status"]["pause_resume"]["is_paused"] = json!(true);
        assert!(Status::u1(&data).unwrap().control);
        for (key, value) in [
            (
                "machine_state_manager",
                json!({"main_state":1,"action_code":130}),
            ),
            (
                "machine_state_manager",
                json!({"main_state":7,"action_code":0}),
            ),
            ("machine_state_manager", Value::Null),
            ("pause_resume", Value::Null),
            ("webhooks", json!({"state":"shutdown"})),
            (
                "print_stats",
                json!({"state":"paused","exception":{"error":"failure"}}),
            ),
        ] {
            let mut bad = data.clone();
            bad["result"]["status"][key] = value;
            assert!(!Status::u1(&bad).unwrap().control);
        }
    }
}
