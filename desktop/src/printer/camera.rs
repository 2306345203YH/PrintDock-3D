use super::{Link, Shared, local_ip, tls};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

type Stream = StreamOwned<ClientConnection, TcpStream>;
const MAX_JPEG: usize = 4 * 1024 * 1024;

pub fn camera_frame(s: &Shared, id: &str) -> Result<Vec<u8>> {
    let link = s
        .links
        .0
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .context("打印机未连接")?;
    let cam = {
        let live = link.live.lock().unwrap();
        ensure!(!live.stopped && live.client.is_some(), "打印机未在线");
        live.report
            .get("ipcam")
            .cloned()
            .context("打印机尚未上报摄像头状态")?
    };
    let jpeg = capture(&link, &cam)?;
    ensure!(
        s.links
            .0
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, &link)),
        "设备连接已变更，请重新取图"
    );
    Ok(jpeg)
}

fn connect(link: &Link, port: u16) -> Result<Stream> {
    ensure!(
        link.local && local_ip(&link.host),
        "摄像头需要已绑定的拓竹局域网连接"
    );
    let ip = link.host.parse::<IpAddr>()?;
    let config = if port == 322 {
        let broker = connect(link, 8883)?;
        let chain = broker
            .conn
            .peer_certificates()
            .context("缺少可信的打印机证书")?;
        tls::camera_config(&link.serial, chain)?
    } else {
        tls::config(Some(&link.serial))?
    };
    let addr = SocketAddr::new(ip, port);
    let socket = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
        .context("机身摄像头服务未连接")?;
    socket.set_read_timeout(Some(Duration::from_secs(6)))?;
    socket.set_write_timeout(Some(Duration::from_secs(4)))?;
    let session = ClientConnection::new(config, ServerName::try_from(link.serial.clone())?)?;
    let mut stream = StreamOwned::new(session, socket);
    stream
        .conn
        .complete_io(&mut stream.sock)
        .context("摄像头未通过设备证书验证或连接超时")?;
    Ok(stream)
}

fn capture(link: &Link, cam: &Value) -> Result<Vec<u8>> {
    match cam["rtsp_url"].as_str() {
        Some("disable") => {
            bail!("请在机身开启局域网实时预览（LAN Only Liveview / Local RTSP Stream）")
        }
        _ if cam["ipcam_dev"] == "0" || cam["ipcam_dev"] == 0 => {
            bail!("机身未报告可用摄像头，请检查安装与连接")
        }
        Some(url) if url.starts_with("rtsps://") => rtsp(link, url),
        _ if ["039", "030", "01S", "01P", "26A"]
            .iter()
            .any(|sn| link.serial.starts_with(sn)) =>
        {
            chamber(link)
        }
        _ => bail!("未上报本地摄像头地址，请检查机身的局域网实时预览设置"),
    }
}

fn chamber(link: &Link) -> Result<Vec<u8>> {
    ensure!(
        !link.password.is_empty() && link.password.len() <= 32,
        "局域网访问码格式异常"
    );
    let mut stream = connect(link, 6000)?;
    let mut auth = [0u8; 80];
    auth[..4].copy_from_slice(&64u32.to_le_bytes());
    auth[4..8].copy_from_slice(&0x3000u32.to_le_bytes());
    auth[16..20].copy_from_slice(b"bblp");
    auth[48..48 + link.password.len()].copy_from_slice(link.password.as_bytes());
    stream.write_all(&auth)?;
    stream.flush()?;
    // Idle A1/A2L cameras can start with a white frame. Their automatic
    // exposure adapts over the next few images on the *same* connection.
    let deadline = Instant::now() + Duration::from_secs(9);
    let mut jpeg = read_jpeg(&mut stream)?;
    for _ in 0..3 {
        if !poor_exposure(&jpeg)? {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining < Duration::from_secs(2) {
            break;
        }
        stream
            .sock
            .set_read_timeout(Some(remaining.min(Duration::from_secs(4))))?;
        jpeg = read_jpeg(&mut stream)?;
    }
    Ok(jpeg)
}

fn poor_exposure(jpeg: &[u8]) -> Result<bool> {
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(2304);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .context("摄像头 JPEG 无法解码")?
        .into_luma8();
    let (mut total, mut white, mut black, mut count) = (0u32, 0u32, 0u32, 0u32);
    for &y in image.as_raw().iter().step_by(101) {
        total += u32::from(y);
        white += u32::from(y >= 245);
        black += u32::from(y <= 10);
        count += 1;
    }
    ensure!(count > 0, "摄像头图像为空");
    Ok(total > 175 * count || total < 32 * count || white * 5 > count || black * 2 > count)
}

fn read_jpeg(reader: &mut impl Read) -> Result<Vec<u8>> {
    let mut header = [0u8; 16];
    reader
        .read_exact(&mut header)
        .context("未收到图像，请检查摄像头或是否已有其他客户端占用")?;
    let size = u32::from_le_bytes(header[..4].try_into()?) as usize;
    ensure!((4..=MAX_JPEG).contains(&size), "摄像头未返回可用 JPEG 图像");
    let mut jpeg = vec![0; size];
    reader
        .read_exact(&mut jpeg)
        .context("摄像头图像未接收完整")?;
    ensure!(
        jpeg.starts_with(&[0xff, 0xd8, 0xff]) && jpeg.ends_with(&[0xff, 0xd9]),
        "摄像头图像格式无效"
    );
    Ok(jpeg)
}

struct LiveView<'a> {
    socket: BufReader<Stream>,
    password: &'a str,
    auth: Option<digest_auth::WwwAuthenticateHeader>,
    cseq: u32,
}

// P3C sends an interleaved RTCP report before the textual PLAY response.
fn skip_early_packets(reader: &mut impl BufRead) -> Result<()> {
    for _ in 0..8 {
        if reader.fill_buf()?.first() != Some(&b'$') {
            return Ok(());
        }
        let mut header = [0u8; 4];
        reader.read_exact(&mut header)?;
        let size = u16::from_be_bytes([header[2], header[3]]) as u64;
        ensure!(
            std::io::copy(&mut reader.by_ref().take(size), &mut std::io::sink())? == size,
            "摄像头控制包不完整"
        );
    }
    bail!("未收到摄像头播放确认")
}

impl LiveView<'_> {
    fn request(&mut self, verb: &str, uri: &str, options: &str) -> Result<(String, String)> {
        for _ in 0..2 {
            self.cseq += 1;
            let mut cmd = format!("{verb} {uri} RTSP/1.0\r\nCSeq: {}\r\n{options}", self.cseq);
            if let Some(auth) = &mut self.auth {
                let ctx = digest_auth::AuthContext::new_with_method(
                    "bblp",
                    self.password,
                    uri,
                    None::<&[u8]>,
                    verb.into(),
                );
                let answer = auth
                    .respond(&ctx)
                    .map_err(|_| anyhow::anyhow!("摄像头身份验证请求失败"))?;
                cmd.push_str(&format!("Authorization: {answer}\r\n"));
            }
            cmd.push_str("\r\n");
            let writer = self.socket.get_mut();
            writer.write_all(cmd.as_bytes())?;
            writer.flush()?;
            let mut session = String::new();
            let mut status = 0;
            let mut length = 0;
            let mut challenge = None;
            if verb == "PLAY" {
                skip_early_packets(&mut self.socket)?;
            }
            let mut header = self.socket.by_ref().take(16 * 1024);
            loop {
                let mut line = String::new();
                header.read_line(&mut line)?;
                ensure!(line.ends_with('\n'), "摄像头响应不完整");
                if line.trim().is_empty() {
                    break;
                }
                if let Some(msg) = line.strip_prefix("RTSP/1.0 ") {
                    status = msg
                        .split_whitespace()
                        .next()
                        .context("摄像头未返回状态")?
                        .parse::<u16>()?;
                } else if let Some((key, val)) = line.split_once(':') {
                    match key.to_ascii_lowercase().as_str() {
                        "content-length" => length = val.trim().parse::<usize>()?,
                        "www-authenticate" => challenge = Some(val.trim().to_owned()),
                        "session" => {
                            session = val
                                .split(';')
                                .next()
                                .context("缺少摄像头会话")?
                                .trim()
                                .to_string()
                        }
                        _ => (),
                    }
                }
            }
            ensure!(length <= 65536, "摄像头描述过长");
            let mut buf = vec![0; length];
            self.socket.read_exact(&mut buf)?;
            if status == 401 && self.auth.is_none() {
                self.auth = Some(
                    digest_auth::parse(&challenge.context("摄像头未返回验证方式")?)
                        .map_err(|_| anyhow::anyhow!("当前摄像头验证方式不受支持"))?,
                );
                continue;
            }
            ensure!(status == 200, "摄像头会话未获确认（RTSP {status}）");
            return Ok((session, String::from_utf8(buf)?));
        }
        bail!("摄像头身份验证失败")
    }
}

fn rtsp(link: &Link, url: &str) -> Result<Vec<u8>> {
    let src = reqwest::Url::parse(url)?;
    ensure!(
        src.host_str() == Some(link.host.as_str())
            && src.port() == Some(322)
            && src.path() == "/streaming/live/1",
        "机身上报的摄像头地址不匹配"
    );
    let base = format!("rtsps://{}:322/streaming/live/1", link.host);
    let mut client = LiveView {
        socket: BufReader::new(connect(link, 322)?),
        password: &link.password,
        auth: None,
        cseq: 0,
    };
    let (_, sdp) = client.request("DESCRIBE", &base, "Accept: application/sdp\r\n")?;
    let video = sdp
        .split("m=video ")
        .nth(1)
        .context("缺少视频轨道")?
        .split("\nm=")
        .next()
        .context("视频描述无效")?;
    ensure!(video.contains("H264/90000"), "未收到 H264 视频描述");
    let track = video
        .lines()
        .find_map(|l| l.strip_prefix("a=control:"))
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'='))
        .context("视频轨道标识无效")?;
    let mut frame = Vec::new();
    if let Some((_, sets)) = video.split_once("sprop-parameter-sets=") {
        let list = sets
            .split([';', '\r', '\n', ' '])
            .next()
            .context("缺少 H.264 参数")?;
        for data in list.split(',') {
            frame.extend_from_slice(&[0, 0, 0, 1]);
            frame.extend(STANDARD.decode(data)?);
        }
    }
    let (session, _) = client.request(
        "SETUP",
        &format!("{base}/{track}"),
        "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
    )?;
    ensure!(
        !session.is_empty() && session.bytes().all(|b| b.is_ascii_alphanumeric()),
        "摄像头会话无效"
    );
    client.request(
        "PLAY",
        &base,
        &format!("Session: {session}\r\nRange: npt=0.000-\r\n"),
    )?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut packet = vec![0; 65535];
    let mut keyframe = false;
    while Instant::now() < deadline && frame.len() < 8 * 1024 * 1024 {
        let mut header = [0; 4];
        client
            .socket
            .read_exact(&mut header)
            .context("无法接收摄像头数据")?;
        ensure!(header[0] == b'$', "摄像头未发送交错 RTP");
        let size = u16::from_be_bytes([header[2], header[3]]) as usize;
        client.socket.read_exact(&mut packet[..size])?;
        if header[1] != 0 {
            continue;
        }
        append_packet(&packet[..size], &mut frame, &mut keyframe)?;
        if keyframe && packet[1] & 0x80 != 0 {
            drop(client);
            return decode_frame(&frame, "h264");
        }
    }
    bail!("未收到完整视频关键帧")
}

// RFC 6184. Only retain decoder parameters and one complete intra frame.
fn append_packet(packet: &[u8], frame: &mut Vec<u8>, keyframe: &mut bool) -> Result<()> {
    ensure!(packet.len() >= 12 && packet[0] >> 6 == 2, "RTP 头无效");
    let mut offset = 12 + usize::from(packet[0] & 15) * 4;
    if packet[0] & 16 != 0 {
        ensure!(packet.len() >= offset + 4, "RTP 扩展头不完整");
        offset += 4 + usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]])) * 4;
    }
    let mut end = packet.len();
    if packet[0] & 32 != 0 {
        end = end
            .checked_sub(packet[end - 1] as usize)
            .context("RTP 填充无效")?
    }
    ensure!(end > offset, "RTP 数据不完整");
    let payload = &packet[offset..end];
    let kind = payload[0] & 31;
    match kind {
        5 | 7 | 8 => {
            frame.extend_from_slice(&[0, 0, 0, 1]);
            frame.extend_from_slice(payload);
            *keyframe |= kind == 5;
        }
        28 if payload.len() > 2 && payload[1] & 31 == 5 => {
            if payload[1] & 128 != 0 {
                frame.extend_from_slice(&[0, 0, 0, 1, (payload[0] & 0xe0) | 5]);
                *keyframe = true;
            }
            if *keyframe {
                frame.extend_from_slice(&payload[2..])
            }
        }
        _ => (),
    }
    Ok(())
}

// The locally installed decoder only receives a raw video frame through a
// pipe. Network addresses and camera credentials never cross this boundary.
pub(crate) fn decode_frame(frame: &[u8], format: &str) -> Result<Vec<u8>> {
    let paths = std::env::var_os("PATH").context("没有可用的运行路径")?;
    let exe = std::env::split_paths(&paths)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("ffmpeg.exe"))
        .find(|p| p.is_file())
        .context("请在本机安装 FFmpeg 并重启 PrintDock")?;
    let mut child = Command::new(exe)
        .creation_flags(0x08000000)
        .env_remove("FFREPORT")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "pipe",
            "-max_pixels",
            "9437184",
            "-threads",
            "1",
            "-f",
            format,
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-c:v",
            "mjpeg",
            "-q:v",
            "2",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动本机 FFmpeg")?;
    let mut input = child.stdin.take().context("无法写入解码器")?;
    let mut output = child
        .stdout
        .take()
        .context("无法读取解码器")?
        .take((MAX_JPEG + 1) as u64);
    let mut jpeg = Vec::new();
    std::thread::scope(|scope| -> Result<()> {
        let write = scope.spawn(move || input.write_all(frame));
        let read = scope.spawn(|| output.read_to_end(&mut jpeg));
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "摄像头关键帧解码失败");
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("摄像头解码超时")
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        write
            .join()
            .map_err(|_| anyhow::anyhow!("写入解码器失败"))??;
        read.join()
            .map_err(|_| anyhow::anyhow!("读取解码器失败"))??;
        Ok(())
    })?;
    ensure!(
        jpeg.len() <= MAX_JPEG
            && jpeg.starts_with(&[0xff, 0xd8, 0xff])
            && jpeg.ends_with(&[0xff, 0xd9]),
        "未获得有效视频帧"
    );
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_wait_for_another_frame_when_exposure_is_poor() -> Result<()> {
        for (luma, poor) in [
            (0, true),
            (20, true),
            (118, false),
            (156, false),
            (222, true),
            (255, true),
        ] {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
                &[luma; 32 * 32],
                32,
                32,
                image::ExtendedColorType::L8,
            )?;
            assert_eq!(poor_exposure(&jpeg)?, poor);
        }
        assert!(poor_exposure(&[0, 1, 2]).is_err());
        Ok(())
    }
    #[test]
    fn chamber_requires_complete_bounded_jpeg() {
        let good = b"\xff\xd8\xff\xdb\xff\xd9";
        let mut msg = [0_u8; 16].to_vec();
        msg[0] = good.len() as u8;
        msg.extend_from_slice(good);
        assert_eq!(read_jpeg(&mut msg.as_slice()).unwrap(), good);
        assert!(read_jpeg(&mut &msg[..msg.len() - 1]).is_err());
        msg[17] = 0;
        assert!(read_jpeg(&mut msg.as_slice()).is_err());
        msg[3] = 1;
        assert!(read_jpeg(&mut msg.as_slice()).is_err());
    }

    #[test]
    fn p3c_rtcp_may_precede_play_reply() {
        let mut stream = &b"$\x01\x00\x04\xff\xfe\x00\x00RTSP/1.0 200 OK\r\n"[..];
        skip_early_packets(&mut stream).unwrap();
        assert_eq!(stream, b"RTSP/1.0 200 OK\r\n");
        assert!(skip_early_packets(&mut &b"$\x01\x00\x04\xff"[..]).is_err());
    }

    #[test]
    fn h264_fragmented_idr_and_bad_rtp() {
        let mut output = Vec::new();
        let mut found = false;
        let packet = |v: &[u8]| {
            let mut result = vec![0; 12];
            result[0] = 0x80;
            result.extend_from_slice(v);
            result
        };
        for body in [[0x67, 1, 2], [0x68, 3, 4], [0x7c, 0x85, 5], [0x7c, 0x45, 6]] {
            append_packet(&packet(&body), &mut output, &mut found).unwrap();
        }
        assert!(found);
        assert_eq!(
            output,
            vec![
                0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 4, 0, 0, 0, 1, 0x65, 5, 6
            ]
        );
        assert!(append_packet(&[0xff; 8], &mut output, &mut found).is_err());
        let mut bad = packet(&[0xff]);
        bad[0] = 0xa0;
        assert!(append_packet(&bad, &mut output, &mut found).is_err());
    }
}
