//! U1's stock LAN monitor publishes one JPEG at a fixed Moonraker path.
mod light;
pub use light::with_light;

use super::{Link, Shared, Url, Uuid, json};
use anyhow::{Context, Result, ensure};
use reqwest::header::{CACHE_CONTROL, CONTENT_TYPE, DATE, HeaderMap, LAST_MODIFIED};
use std::{io::Read, net::TcpStream, thread, time::Duration};
use tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig};

const MAX_FRAME: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

pub fn camera_frame(s: &Shared, id: &str) -> Result<Vec<u8>> {
    capture(&Link::load(s, id)?)
}

fn capture(link: &Link) -> Result<Vec<u8>> {
    ensure!(link.u1, "该设备未配置快造 U1 摄像头。");
    if let Some(bytes) = snapshot(link)? {
        return Ok(bytes);
    }

    // Some firmware omits this camera from /server/webcams/list. Use only
    // the registered printer's pinned address, never a device-supplied URL.
    let mut url = Url::parse(&format!("{}/websocket", link.base))?;
    url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
        .map_err(|_| anyhow::anyhow!("U1 摄像头地址无效。"))?;
    let mut request = url.as_str().into_client_request()?;
    if let Some(key) = &link.api_key {
        request.headers_mut().insert("x-api-key", key.clone());
    }
    let stream =
        TcpStream::connect_timeout(&link.address, TIMEOUT).context("U1 摄像头连接失败。")?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let config = WebSocketConfig::default().max_message_size(Some(65536));
    let (mut ws, _) = tungstenite::client_tls_with_config(request, stream, Some(config), None)
        .map_err(|_| anyhow::anyhow!("无法连接 U1 摄像头订阅服务。"))?;
    let id = (Uuid::new_v4().as_u128() % 1_000_000_000) as u64 + 1;
    let message = json!({"jsonrpc":"2.0", "id":id, "method":"camera.start_monitor",
        "params":{"domain":"lan","interval":0,"expect_pw":true,"req_id":id}});
    ws.send(Message::text(message.to_string()))
        .context("U1 摄像头订阅失败。")?;

    // An RPC acknowledgement alone does not guarantee a new image.
    // Never send camera.stop_monitor: that would stop other LAN viewers.
    let result = wait_for_image(link);
    let _ = ws.close(None);
    result
}

fn wait_for_image(link: &Link) -> Result<Vec<u8>> {
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(350));
        if let Some(bytes) = snapshot(link)? {
            return Ok(bytes);
        }
    }
    anyhow::bail!("U1 未提供新画面，请检查摄像头和局域网权限。")
}

fn fresh(headers: &HeaderMap) -> bool {
    // Both timestamps are from the printer, independent of the PC's clock.
    let timestamp = |key| {
        chrono::DateTime::parse_from_rfc2822(headers.get(key)?.to_str().ok()?)
            .ok()
            .map(|t| t.timestamp())
    };
    matches!((timestamp(DATE), timestamp(LAST_MODIFIED)), (Some(now), Some(then)) if (0..=2).contains(&(now - then)))
}

fn snapshot(link: &Link) -> Result<Option<Vec<u8>>> {
    let response = link
        .http
        .get(format!(
            "{}/server/files/camera/monitor.jpg?t={}",
            link.base,
            Uuid::new_v4().simple()
        ))
        .header(CACHE_CONTROL, "no-cache")
        .timeout(TIMEOUT)
        .send()
        .context("U1 画面读取失败。")?;
    // The firmware briefly removes monitor.jpg when it replaces a frame.
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    ensure!(
        response.status().as_u16() == 200,
        "U1 摄像头返回 HTTP {}",
        response.status().as_u16()
    );
    ensure!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|v| v
                .split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("image/jpeg"))),
        "U1 摄像头响应不是 JPEG。"
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= MAX_FRAME),
        "U1 摄像头画面过大。"
    );
    if !fresh(response.headers()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_FRAME + 1)
        .read_to_end(&mut bytes)
        .context("U1 摄像头画面不完整。")?;
    ensure!(bytes.len() as u64 <= MAX_FRAME, "U1 摄像头画面过大。");
    if !bytes.starts_with(&[0xff, 0xd8, 0xff]) || !bytes.ends_with(&[0xff, 0xd9]) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    const HEADERS: &str = "Date: Tue, 29 Dec 2026 05:49:40 GMT\r\nLast-Modified: Tue, 29 Dec 2026 05:49:39 GMT\r\nContent-Type: image/jpeg\r\n";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0frame\xff\xd9";

    fn serve(listener: &TcpListener, status: u16, headers: &str, body: &[u8]) {
        let mut conn = listener.accept().unwrap().0;
        conn.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut lines = BufReader::new(&conn).lines();
        assert!(
            lines
                .next()
                .unwrap()
                .unwrap()
                .starts_with("GET /server/files/camera/monitor.jpg?t=")
        );
        let mut key = false;
        for line in lines {
            let line = line.unwrap().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            key |= line == "x-api-key: local-test";
        }
        assert!(key);
        write!(
            conn,
            "HTTP/1.1 {status} Test\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        conn.write_all(body).unwrap();
    }

    #[test]
    fn stock_u1_wakes_lan_monitor_and_only_requests_one_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = listener.local_addr().unwrap().to_string();
        let link = Link::new("moonraker", &base, "local-test", "Snapmaker U1").unwrap();
        let server = thread::spawn(move || {
            serve(&listener, 404, "", b"");
            let socket = listener.accept().unwrap().0;
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut ws = tungstenite::accept(socket).unwrap();
            let request: serde_json::Value =
                serde_json::from_slice(&ws.read().unwrap().into_data()).unwrap();
            assert_eq!(request["method"], "camera.start_monitor");
            assert_eq!(request["params"]["domain"], "lan");
            assert_eq!(request["params"]["req_id"], request["id"]);
            serve(&listener, 200, HEADERS, JPEG);
            assert!(ws.read().unwrap().is_close());
        });
        assert_eq!(capture(&link).unwrap(), JPEG);
        server.join().unwrap();
    }

    #[test]
    fn rejects_stale_incomplete_or_redirected_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = Link::new(
            "moonraker",
            &listener.local_addr().unwrap().to_string(),
            "local-test",
            "Snapmaker U1",
        )
        .unwrap();
        let server = thread::spawn(move || {
            serve(
                &listener,
                200,
                &HEADERS.replace("05:49:39", "05:48:39"),
                JPEG,
            );
            serve(&listener, 200, "Content-Type: image/jpeg\r\n", JPEG);
            serve(&listener, 200, HEADERS, &JPEG[..5]);
            serve(&listener, 302, "Location: /another-service\r\n", b"");
        });
        for _ in 0..3 {
            assert!(snapshot(&link).unwrap().is_none())
        }
        assert!(snapshot(&link).unwrap_err().to_string().contains("302"));
        server.join().unwrap();
    }
}
