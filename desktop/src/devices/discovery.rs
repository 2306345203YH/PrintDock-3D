use super::{
    Api, ApiError, Deserialize, IpAddr, Json, OptionalExtension, Result, Shared, State, Uuid,
    Value, json, local, mask, printer, studio, studio_links,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    time::{Duration, Instant},
};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const PORTS: [u16; 3] = [2021, 1900, 1990];
const TTL: Duration = Duration::from_secs(300);

fn search(socket: &UdpSocket, port: u16) -> std::io::Result<usize> {
    let query = format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{port}\r\nMAN: \"ssdp:discover\"\r\nMX: 3\r\nST: urn:bambulab-com:device:3dprinter:1\r\n\r\n"
    );
    socket.send_to(query.as_bytes(), (GROUP, port))
}

#[derive(Clone)]
pub struct Candidate {
    pub host: String,
    pub serial: Option<String>,
    pub name: String,
    pub model: String,
    port: u16,
}
pub type Candidates = HashMap<String, (Instant, Candidate)>;

pub(super) fn candidate(s: &Shared, id: &str) -> Api<Candidate> {
    let mut cache = s.candidates.lock().unwrap();
    cache.retain(|_, (created, _)| created.elapsed() < TTL);
    cache
        .get(id)
        .map(|(_, found)| found.clone())
        .ok_or_else(|| ApiError(410, "设备发现记录已过期，请重新扫描。".into()))
}

pub(super) fn interfaces() -> Result<BTreeSet<Ipv4Addr>> {
    Ok(if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(v) if !v.is_loopback() && local(i.ip()) => Some(v),
            _ => None,
        })
        .collect())
}

fn announcement(data: &[u8], ip: Ipv4Addr, port: u16, saved: &BTreeSet<&str>) -> Option<Candidate> {
    if !local(ip.into()) || ip.is_loopback() {
        return None;
    }
    let msg = String::from_utf8_lossy(data);
    if !msg.contains("urn:bambulab-com:device:3dprinter") || msg.starts_with("M-SEARCH") {
        return None;
    }
    let fields: HashMap<_, _> = msg
        .lines()
        .filter_map(|s| s.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim()))
        .collect();
    if fields.get("nts") == Some(&"ssdp:byebye") {
        return None;
    }
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| fields.get(*k).copied().filter(|s| !s.is_empty()))
    };
    let raw = pick(&["dev_id", "sn", "serial", "usn"]);
    // An untrusted LAN announcement can only refer to an exact Studio identifier.
    let parts = raw
        .into_iter()
        .flat_map(|id| id.split(|ch: char| !ch.is_ascii_alphanumeric()));
    let serial = parts
        .filter(|id| !id.is_empty())
        .find(|id| saved.contains(*id))
        .map(str::to_owned);
    let redact = |value: &str| {
        let mut text = value.to_string();
        if let Some(id) = raw {
            for part in id
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|p| p.len() >= 8)
            {
                text = text.replace(part, &mask(part));
            }
        }
        text.chars().take(128).collect()
    };
    Some(Candidate {
        host: ip.to_string(),
        serial,
        port,
        name: redact(pick(&["devname.bambu.com", "dev_name", "name"]).unwrap_or("Bambu 打印机")),
        model: pick(&["devmodel.bambu.com", "dev_type", "model"])
            .map(redact)
            .unwrap_or_default(),
    })
}

fn network(ip: Ipv4Addr) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(ip) & 0xffffff00)
}

fn select_interface(cidr: &str, addresses: &BTreeSet<Ipv4Addr>) -> Api<Ipv4Addr> {
    let requested = cidr
        .trim()
        .strip_suffix("/24")
        .and_then(|s| s.parse::<Ipv4Addr>().ok());
    addresses
        .iter()
        .copied()
        .find(|ip| Some(network(*ip)) == requested.map(network))
        .ok_or_else(|| ApiError(400, "仅允许选择本机局域网接口所在的 IPv4 /24 网段。".into()))
}

fn listener(port: u16, addresses: &BTreeSet<Ipv4Addr>) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    socket.set_nonblocking(true)?;
    for ip in addresses {
        // A virtual interface may not support multicast. Broadcasts still arrive on the socket.
        let _ = socket.join_multicast_v4(&GROUP, ip);
    }
    Ok(socket.into())
}

fn search_socket(ip: Ipv4Addr) -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind((ip, 0))?;
    socket.set_nonblocking(true)?;
    socket.set_multicast_ttl_v4(1)?;
    socket2::SockRef::from(&socket).set_multicast_if_v4(&ip)?;
    search(&socket, 2021)?;
    search(&socket, 1990)?;
    Ok(socket)
}

// A1 and A2L answer SSDP requests sent from UDP 2021 to multicast port 1900.
// Keep the sending socket open for replies on the same local port.
fn search_legacy(
    sockets: &[(u16, UdpSocket)],
    addresses: &BTreeSet<Ipv4Addr>,
    selected: Option<Ipv4Addr>,
) {
    let Some((_, socket)) = sockets.iter().find(|(port, _)| *port == 2021) else {
        return;
    };
    for &ip in addresses {
        if !ip.is_private() || selected.is_some_and(|addr| addr != ip) {
            continue;
        }
        if socket2::SockRef::from(socket)
            .set_multicast_if_v4(&ip)
            .is_ok()
        {
            let _ = search(socket, 1900);
        }
    }
}

fn add_studio_hosts(
    s: &Shared,
    found: &mut BTreeMap<Ipv4Addr, Candidate>,
    saved: &BTreeSet<&str>,
) -> Result<()> {
    if s.isolated || saved.is_empty() {
        return Ok(());
    }
    for ip in studio_links::active_hosts()? {
        if !ip.is_private() || found.get(&ip).is_some_and(|d| d.serial.is_some()) {
            continue;
        }
        // An open connection alone cannot identify a printer. No credentials
        // are sent during this handshake.
        let Ok(serial) = printer::studio_identity(ip, saved) else {
            continue;
        };
        let model = printer::machine_name(&serial, "").unwrap_or_else(|| "Bambu Lab".to_owned());
        found.insert(
            ip,
            Candidate {
                host: ip.to_string(),
                name: format!("{model} {}", mask(&serial)),
                serial: Some(serial),
                model,
                port: 8883,
            },
        );
    }
    Ok(())
}

fn scan(s: &Shared, cidr: Option<&str>) -> Api<Json<Value>> {
    let since = Instant::now();
    let addresses = interfaces()?;
    let selected = cidr.map(|v| select_interface(v, &addresses)).transpose()?;
    let config = studio::config(s)?;
    let saved = studio::saved(&config);
    let mut sockets = Vec::new();
    for port in PORTS {
        if let Ok(socket) = listener(port, &addresses) {
            sockets.push((port, socket))
        }
    }
    let passive = sockets.len();
    for &ip in &addresses {
        if selected.is_some_and(|addr| addr != ip) || !ip.is_private() {
            continue;
        }
        match search_socket(ip) {
            Ok(search) => sockets.push((2021, search)),
            Err(e) if selected.is_some() => return Err(e.into()),
            Err(_) => continue,
        }
    }
    let mut data = [0u8; 8192];
    search_legacy(&sockets, &addresses, selected);
    let mut found = BTreeMap::new();
    let deadline = since + Duration::from_secs(9);
    let mut repeat = true;
    while !sockets.is_empty() && Instant::now() < deadline {
        if repeat && since.elapsed() >= Duration::from_secs(4) {
            search_legacy(&sockets, &addresses, selected);
            for (_, socket) in &sockets[passive..] {
                let _ = search(socket, 2021);
                let _ = search(socket, 1990);
            }
            repeat = false;
        }
        for (port, socket) in &sockets {
            match socket.recv_from(&mut data) {
                Ok((len, SocketAddr::V4(source))) => {
                    let ip = *source.ip();
                    if addresses.contains(&ip)
                        || selected.is_some_and(|addr| network(addr) != network(ip))
                    {
                        continue;
                    }
                    let service = if PORTS.contains(&source.port()) {
                        source.port()
                    } else {
                        *port
                    };
                    if let Some(item) = announcement(&data[..len], ip, service, &saved) {
                        found.insert(ip, item);
                    }
                }
                Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e.into()),
                _ => (),
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if selected.is_none() {
        add_studio_hosts(s, &mut found, &saved)?;
    }
    if sockets.is_empty() && found.is_empty() {
        return Err(ApiError(
            503,
            "无法监听拓竹广播，未匹配到 Studio 连接，请检查本机网络".into(),
        ));
    }
    drop(sockets);
    let db = s.db()?;
    let mut devices = Vec::new();
    for (ip, item) in found {
        let reachable = |port| {
            TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(350))
                .is_ok()
        };
        let mqtt = reachable(8883);
        let ftps = reachable(990);
        let serial = item.serial.as_deref();
        let registered:Option<(bool,String)>=db.query_row(
            "SELECT mqtt_connected,connection_error FROM printers WHERE serial=? AND host<>'' AND adapter='bambu'",
            [serial],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let id = Uuid::new_v4().to_string();
        devices.push(json!({"host":item.host,"name":item.name,"model":item.model,"candidate_id":id,
            "discovery_method":if item.port==8883 {"studio"}else{"ssdp"},
            "serial_masked":serial.map(mask),"serial_missing":serial.is_none(),"discovery_port":item.port,
            "port_probe_complete":true,"mqtt_port_reachable":mqtt,"ftps_port_reachable":ftps,
            "lan_services_reachable":mqtt||ftps,"studio_saved":serial.is_some(),
            "studio_lan_bound":serial.is_some_and(|sn|studio::bound(&config,sn)),
            "printdock_registered":registered.is_some(),"mqtt_connected":registered.as_ref().is_some_and(|r|r.0),
            "connection_error":registered.map(|(_,err)|err)
        }));
        let mut cache = s.candidates.lock().unwrap();
        cache.retain(|_, (created, _)| created.elapsed() < TTL);
        cache.insert(id, (Instant::now(), item));
    }
    Ok(Json(
        json!({"devices":devices,"interfaces":addresses,"bambu_ports":PORTS,
            "cidr":selected.map(|ip|format!("{}/24",network(ip))),"scanned":devices.len(),"duration_ms":since.elapsed().as_millis(),
            "discovery_method":if selected.is_some() {"bambu_ssdp_search"} else {"studio_and_ssdp"}
        }),
    ))
}

pub(super) async fn discover(State(s): State<Shared>) -> Api<Json<Value>> {
    tokio::task::spawn_blocking(move || scan(&s, None)).await?
}
#[derive(Deserialize)]
pub(super) struct Subnet {
    cidr: String,
}

pub(super) async fn subnet(State(s): State<Shared>, Json(input): Json<Subnet>) -> Api<Json<Value>> {
    tokio::task::spawn_blocking(move || scan(&s, Some(&input.cidr))).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_only_uses_sender_and_matches_exact_saved_serial() {
        let data=b"NOTIFY * HTTP/1.1\r\nNT: urn:bambulab-com:device:3dprinter:1\r\nUSN: uuid:printer::TESTSN123456789\r\nLocation: http://example.org\r\nDev_Name: Printer TESTSN123456789\r\nDevModel.bambu.com: C11\r\n";
        let ids = BTreeSet::from(["TESTSN123456789"]);
        let source = Ipv4Addr::new(192, 168, 1, 3);
        let found = announcement(data, source, 2021, &ids).unwrap();
        assert_eq!(found.host, "192.168.1.3");
        assert_eq!(found.model, "C11");
        assert_eq!(found.serial.as_deref(), Some("TESTSN123456789"));
        assert!(!found.name.contains("TESTSN"));
        assert!(
            announcement(data, source, 2021, &BTreeSet::from(["SN123456789"]))
                .unwrap()
                .serial
                .is_none()
        );
        assert!(announcement(data, Ipv4Addr::new(203, 0, 113, 3), 2021, &ids).is_none());
        assert!(announcement(b"generic UPnP", source, 1900, &ids).is_none());
    }

    #[test]
    fn subnet_must_contain_local_interface_and_be_24() {
        let hosts = BTreeSet::from([Ipv4Addr::new(192, 168, 2, 11)]);
        assert!(select_interface("192.168.2.0/24", &hosts).is_ok());
        assert!(select_interface("192.168.1.0/24", &hosts).is_err());
        assert!(select_interface("192.168.2.0/16", &hosts).is_err());
    }
}
