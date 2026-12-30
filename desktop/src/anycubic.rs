mod details;
mod dispatch;
mod light;
mod monitor;
mod session;

pub use dispatch::{Selection, StartUnknown, ready, send, validate};
pub use light::with_light;

use crate::{Api, Shared, now, printer::storage::Entry};
use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, routing::post};
use if_addrs::{IfAddr, Ifv4Addr};
use reqwest::blocking::Client;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use socket2::SockRef;
use std::{
    collections::{HashMap, HashSet},
    io::{ErrorKind, Read},
    net::{IpAddr, Ipv4Addr, UdpSocket},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub struct Kx(Mutex<HashMap<String, mpsc::Sender<Request>>>, Mutex<()>);

enum Request {
    List(mpsc::Sender<Result<Vec<Entry>>>),
    Details(String, mpsc::Sender<Result<Value>>),
    Camera(mpsc::Sender<Result<String>>),
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/anycubic/discover", post(discover))
        .route("/api/printers/anycubic", post(bind))
}

#[derive(Deserialize)]
struct Host {
    host: Ipv4Addr,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    ip: Ipv4Addr,
    model_id: String,
    model_name: String,
    device_name: String,
    device_type: String,
    ctrl_type: String,
    usn: String,
    token: String,
    ctrl_info_url: String,
}

impl Info {
    fn validate(&self, host: Ipv4Addr) -> Result<()> {
        ensure!(
            self.ip == host && self.usn.starts_with("uuid:fdm:") && self.usn.len() == 26,
            "Kobra X 设备身份不匹配"
        );
        ensure!(
            self.model_id == "20030"
                && self.device_type == "fdm"
                && self.model_name == "Anycubic Kobra X",
            "此地址不是纵维立方 Kobra X"
        );
        ensure!(self.ctrl_type == "lan", "请在 Kobra X 上开启局域网模式");
        ensure!(
            !self.device_name.trim().is_empty()
                && self.device_name.len() <= 128
                && !self.device_name.contains(char::is_control),
            "Kobra X 设备名称异常"
        );
        Ok(())
    }

    fn id(&self) -> String {
        format!(
            "kx-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_URL, self.usn.as_bytes()).simple()
        )
    }

    fn public(&self) -> Value {
        json!({"host":self.ip,"name":self.device_name,"model":self.model_name})
    }
}

fn interfaces() -> Result<Vec<Ifv4Addr>> {
    let addrs = if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|net| match net.addr {
            IfAddr::V4(addr) if addr.ip.is_private() => Some(addr),
            _ => None,
        })
        .collect::<Vec<_>>();
    ensure!(!addrs.is_empty(), "没有可用的局域网连接");
    Ok(addrs)
}

fn on_lan(host: Ipv4Addr, addrs: &[Ifv4Addr]) -> bool {
    host.is_private()
        && addrs
            .iter()
            .all(|a| host != a.ip && Some(host) != a.broadcast)
        && addrs.iter().any(|a| {
            let net = a.ip & a.netmask;
            host != net && host & a.netmask == net
        })
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(4))
        .build()?)
}

fn info(http: &Client, host: Ipv4Addr) -> Result<Info> {
    ensure!(
        on_lan(host, &interfaces()?),
        "请输入本机所在局域网内的 Kobra X 地址"
    );
    let response = http
        .get(format!("http://{host}:18910/info"))
        .send()
        .context("无法连接 Kobra X，请核对 IP 和局域网模式")?;
    ensure!(response.status().is_success(), "Kobra X 未返回设备信息");
    let data: Info =
        serde_json::from_reader(response.take(16384)).context("Kobra X 返回的设备信息无效")?;
    data.validate(host)?;
    Ok(data)
}

fn find() -> Result<Vec<Value>> {
    let addrs = interfaces()?;
    let mut sockets = Vec::new();
    for addr in &addrs {
        let Ok(socket) = UdpSocket::bind((addr.ip, 0)) else {
            continue;
        };
        if SockRef::from(&socket)
            .set_multicast_if_v4(&addr.ip)
            .is_err()
        {
            continue;
        }
        socket.set_nonblocking(true)?;
        socket.set_multicast_ttl_v4(1)?;
        sockets.push(socket);
    }
    let mut hosts = HashSet::new();
    let mut sent = false;
    let mut buf = [0; 8192];
    for timeout in [400, 2200] {
        for socket in &sockets {
            let message = b"M-SEARCH * HTTP/1.1\r\nHost: 239.255.255.250:1900\r\nST: ac:3dprinter:\r\nMan: \"ssdp:discover\"\r\nMX: 2\r\n\r\n";
            sent |= socket.send_to(message, "239.255.255.250:1900").is_ok();
        }
        ensure!(sent, "无法发送纵维立方局域网发现请求");
        let deadline = Instant::now() + Duration::from_millis(timeout);
        while Instant::now() < deadline && hosts.len() < 8 {
            for socket in &sockets {
                let (size, from) = match socket.recv_from(&mut buf) {
                    Ok(v) => v,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
                    Err(e) => return Err(e.into()),
                };
                let IpAddr::V4(host) = from.ip() else {
                    continue;
                };
                // Some Kobra X firmware answers the vendor-specific search with an empty datagram.
                let packet = String::from_utf8_lossy(&buf[..size]).to_ascii_lowercase();
                if from.port() == 1900
                    && on_lan(host, &addrs)
                    && (size == 0
                        || packet.contains("ac:3dprinter:")
                        || packet.contains(":18910/info"))
                {
                    hosts.insert(host);
                }
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
    let http = client()?;
    Ok(hosts
        .into_iter()
        .filter_map(|host| info(&http, host).ok().map(|d| d.public()))
        .collect())
}

async fn discover() -> Api<Json<Value>> {
    let devices = tokio::task::spawn_blocking(find).await??;
    Ok(Json(json!({"devices":devices})))
}

async fn bind(State(s): State<Shared>, Json(input): Json<Host>) -> Api<Json<Value>> {
    let data = tokio::task::spawn_blocking(move || info(&client()?, input.host)).await??;
    let id = data.id();
    s.db()?.execute("INSERT INTO printers(id,serial,name,model,source,adapter,host,online,state,firmware_control,mqtt_connected,last_seen,created_at,updated_at)
        VALUES (?1,?1,?2,?3,'lan','anycubic',?4,1,'局域网在线',0,0,?5,?5,?5)
        ON CONFLICT(id) DO UPDATE SET host=?4,online=1,state='局域网在线',mqtt_connected=0,firmware_control=0,connection_error='',last_seen=?5,updated_at=?5",
        params![id,data.device_name,data.model_name,data.ip.to_string(),now()])?;
    start(&s, &id)?;
    Ok(Json(json!({"id":id,"message":"已连接纵维立方 Kobra X"})))
}

fn request<T>(
    s: &Shared,
    id: &str,
    build: impl FnOnce(mpsc::Sender<Result<T>>) -> Request,
) -> Result<T> {
    let (tx, rx) = mpsc::channel();
    let links = s.kx.0.lock().unwrap();
    links
        .get(id)
        .context("尚未连接 Kobra X")?
        .send(build(tx))
        .map_err(|_| anyhow::anyhow!("Kobra X 已离线"))?;
    drop(links);
    rx.recv_timeout(Duration::from_secs(7))
        .context("Kobra X 未及时响应")?
}

pub fn list(s: &Shared, id: &str) -> Result<Vec<Entry>> {
    request(s, id, Request::List)
}

fn safe_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".gcode") || lower.ends_with(".3mf"))
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\', ':'])
        && !name.contains(char::is_control)
}

pub fn details(s: &Shared, id: &str, entry: &Entry) -> Result<Value> {
    ensure!(safe_file(&entry.path), "Kobra X 文件名无效");
    let body = request(s, id, |tx| Request::Details(entry.path.clone(), tx))?;
    details::summary(&body)
}

pub fn snapshot(s: &Shared, id: &str) -> Result<Vec<u8>> {
    let url = request(s, id, Request::Camera)?;
    let mut input = client()?
        .get(url)
        .send()
        .context("无法读取 Kobra X 摄像头")?;
    ensure!(input.status().is_success(), "Kobra X 摄像头不可用");
    // Bound the input and stop at the first complete AVC keyframe. Never pass a URL to ffmpeg.
    let mut frame = vec![0; 13];
    input.read_exact(&mut frame)?;
    ensure!(
        &frame[..4] == b"FLV\x01" && frame[5..9] == [0, 0, 0, 9],
        "Kobra X 视频格式不受支持"
    );
    loop {
        let at = frame.len();
        let mut tag = [0u8; 11];
        input.read_exact(&mut tag)?;
        let size = u32::from_be_bytes([0, tag[1], tag[2], tag[3]]) as usize;
        ensure!(at + size + 15 <= 4 * 1024 * 1024, "Kobra X 视频关键帧过大");
        frame.extend_from_slice(&tag);
        frame.resize(at + size + 15, 0);
        input.read_exact(&mut frame[at + 11..])?;
        if tag[0] == 9 && size >= 2 && frame[at + 11..at + 13] == [0x17, 1] {
            return crate::printer::decode_frame(&frame, "flv");
        }
    }
}

pub fn start(s: &Shared, id: &str) -> Result<()> {
    s.beds.invalidate(id);
    let host = s
        .db()?
        .query_row(
            "SELECT host FROM printers WHERE id=? AND adapter='anycubic'",
            [id],
            |r| r.get::<_, String>(0),
        )?
        .parse::<Ipv4Addr>()?;
    let (tx, rx) = mpsc::channel();
    let weak = Arc::downgrade(s);
    let key = id.to_owned();
    let mut links = s.kx.0.lock().unwrap();
    thread::Builder::new()
        .name("anycubic-lan".into())
        .spawn(move || {
            while let Err(err) = monitor::run(&weak, &key, host, &rx) {
                let Some(state) = weak.upgrade() else { break };
                let guard = state.kx.0.lock().unwrap();
                if matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                    break;
                }
                state.beds.invalidate(&key);
                let update = state.db().and_then(|db| {
                    db.execute(
                        "UPDATE printers SET online=0,mqtt_connected=0,firmware_control=0,
                         state='连接失败',connection_error=?2,updated_at=?3 WHERE id=?1",
                        params![key, err.to_string(), now()],
                    )?;
                    Ok(())
                });
                if let Err(e) = update {
                    eprintln!("无法记录 Kobra X 状态：{e}");
                }
                drop(guard);
                drop(state);
                if matches!(
                    rx.recv_timeout(Duration::from_secs(15)),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                ) {
                    break;
                }
            }
        })?;
    links.insert(id.to_owned(), tx);
    Ok(())
}

pub fn stop(s: &Shared, id: &str) {
    s.kx.0.lock().unwrap().remove(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_identity_without_forwarding_credentials() {
        let mut info: Info = serde_json::from_value(json!({
            "ip":"192.168.0.17","modelId":"20030","modelName":"Anycubic Kobra X",
            "deviceName":"KX","deviceType":"fdm","ctrlType":"lan","token":"sensitive","ctrlInfoUrl":"private",
            "usn":"uuid:fdm:11-22-33-44-55-66"
        }))
        .unwrap();
        assert!(info.validate(info.ip).is_ok());
        assert_eq!(
            info.public(),
            json!({"host":"192.168.0.17","name":"KX","model":"Anycubic Kobra X"})
        );
        assert!(info.validate(Ipv4Addr::LOCALHOST).is_err());
        let id = info.id();
        info.ip = "192.168.0.33".parse().unwrap();
        assert_eq!(info.id(), id);
        info.model_id = "20031".into();
        assert!(info.validate(info.ip).is_err());
    }

    #[test]
    fn restrict_device_ips_to_lan() {
        let nets = [Ifv4Addr {
            ip: "192.168.0.4".parse().unwrap(),
            netmask: "255.255.254.0".parse().unwrap(),
            broadcast: Some("192.168.1.255".parse().unwrap()),
            prefixlen: 23,
        }];
        assert!(on_lan("192.168.1.70".parse().unwrap(), &nets));
        for host in [
            "8.8.8.8",
            "127.0.0.1",
            "192.168.0.4",
            "192.168.1.255",
            "192.168.2.23",
        ] {
            assert!(!on_lan(host.parse().unwrap(), &nets));
        }
    }
}
