use super::{Link, Shared, Source, ams, ftps, local_ip, submit, tls};
use anyhow::{Context, Result, ensure};
use md5::Md5;
use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub modified: Option<i64>,
}

pub(super) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name.trim() == name
        && !name.contains(['/', '\\', ':', '?', '#', '*', '%'])
        && !name.chars().any(char::is_control)
}

pub(super) fn supported(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    path.len() <= 1024
        && path.split('/').all(safe_name)
        && (lower.ends_with(".3mf") || lower.ends_with(".gcode"))
}

pub(super) fn has_internal(link: &Link) -> bool {
    ["20P", "331", "22E", "093", "094", "239", "31B"]
        .iter()
        .any(|prefix| link.serial.starts_with(prefix))
}

fn current(s: &Shared, id: &str) -> Result<Arc<Link>> {
    let link = s
        .links
        .0
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .context("打印机未连接")?;
    ensure!(
        link.local && local_ip(&link.host),
        "读取机内文件需要拓竹局域网连接"
    );
    let live = link.live.lock().unwrap();
    ensure!(!live.stopped && live.client.is_some(), "打印机连接已断开");
    drop(live);
    Ok(link)
}

pub fn list(s: &Shared, id: &str) -> Result<Vec<Entry>> {
    Ok(directory(s, id)?.0)
}

pub fn directory(s: &Shared, id: &str) -> Result<(Vec<Entry>, bool)> {
    let link = current(s, id)?;
    let (mut files, restricted) = if has_internal(&link) {
        let mut t = Tunnel::connect(&link)?;
        let mut files = t.models(true)?;
        files.extend(t.models(false)?);
        (files, !t.internal_download)
    } else {
        (ftps::list(&link)?, false)
    };
    files.retain(|f| !f.path.contains(&link.password) && !f.path.contains(&link.serial));
    files.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    ensure!(
        Arc::ptr_eq(&link, &current(s, id)?),
        "设备连接已改变，请刷新文件列表"
    );
    Ok((files, restricted))
}

pub fn download(s: &Shared, id: &str, entry: &Entry, work: &Path) -> Result<PathBuf> {
    let link = current(s, id)?;
    let output = work.join(if entry.path.to_ascii_lowercase().ends_with(".3mf") {
        "task.gcode.3mf"
    } else {
        "task.gcode"
    });
    entry.read(&link, &mut File::create_new(&output)?)?;
    ensure!(
        Arc::ptr_eq(&link, &current(s, id)?),
        "设备连接已改变，请刷新文件列表"
    );
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
pub fn start(
    s: &Shared,
    id: &str,
    entry: &Entry,
    plate: usize,
    machine: &str,
    nozzle: &str,
    plan: &ams::Plan,
    job_id: &str,
    sha256: &str,
) -> Result<String> {
    ensure!(
        plate > 0 && entry.path.to_ascii_lowercase().ends_with(".3mf"),
        "请先选择已切片的 3MF 盘号，普通 G-code 不含完整的耗材映射"
    );
    ensure!(
        uuid::Uuid::parse_str(job_id)?.simple().to_string() == job_id,
        "任务编号无效"
    );
    submit(
        s,
        id,
        machine,
        nozzle,
        plan,
        &format!("{job_id}.gcode.3mf"),
        Source::Stored(entry, plate, sha256),
    )
}

impl Entry {
    fn read(&self, link: &Link, out: &mut impl Write) -> Result<()> {
        ensure!(supported(&self.path), "无效的机内切片路径");
        ensure!(
            (1..=512 * 1024 * 1024).contains(&self.size),
            "设备切片为空或超过 512 MiB"
        );
        if has_internal(link) {
            let mut t = Tunnel::connect(link)?;
            let entries = t.models(self.path.starts_with("emmc/"))?;
            ensure!(
                entries.iter().filter(|f| f.path == self.path).count() == 1
                    && entries.contains(self),
                "机内文件已变化或存在重名，请刷新文件列表"
            );
            t.download(self, out)
        } else {
            ftps::read(link, self, out)
        }
    }

    pub(super) fn verify(&self, link: &Link, sha256: &str) -> Result<()> {
        let mut hash = Sha256::new();
        self.read(link, &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()) == sha256,
            "机内切片内容已变化，请重新预览，未启动打印"
        );
        Ok(())
    }

    pub(super) fn select(&self, payload: &mut Value, plate: usize, native: bool) -> Result<()> {
        ensure!(
            plate > 0 && supported(&self.path) && self.path.to_ascii_lowercase().ends_with(".3mf"),
            "无效的切片或盘号"
        );
        let print = &mut payload["print"];
        ensure!(print["command"] == "project_file", "缺少打印任务");
        // Studio's print-from-device form names one exact location. The upload
        // URI brtc://emmc/ can resolve a same-named USB cache file first.
        let (root, path) = if let Some(path) = self.path.strip_prefix("emmc/") {
            ensure!(native, "设备没有内部模型存储");
            let name = path
                .strip_prefix("history/")
                .filter(|s| safe_name(s))
                .context("设备内置样例暂不支持直接打印，请使用机身的打印菜单")?;
            ("file:///userdata/model/history/", name)
        } else if native {
            ("file:///media/usb0/", self.path.as_str())
        } else {
            ("file:///sdcard/", self.path.as_str())
        };
        print["file"] = json!(path.rsplit('/').next().context("设备文件名无效")?);
        print["url"] = json!(format!("{root}{path}"));
        print["md5"] = json!("from_sd_card");
        print["param"] = json!(format!("Metadata/plate_{plate}.gcode"));
        Ok(())
    }
}

// Local BambuStudio file browser. Unlike A1/P1's camera on the same port,
// these models expose an authenticated listing and file download session.
type Stream = StreamOwned<ClientConnection, TcpStream>;

struct Tunnel {
    stream: Stream,
    seq: u32,
    internal_download: bool,
}

const LOGIN: u32 = 0x0001_013f;
const CTRL: u32 = 0x0002_013f;

impl Tunnel {
    fn connect(link: &Link) -> Result<Self> {
        ensure!(
            link.password.is_ascii() && link.password.len() == 8,
            "局域网访问码格式不适用于机内文件服务"
        );
        let name = ServerName::try_from(link.serial.clone())?;
        let mut broker = ClientConnection::new(tls::config(Some(&link.serial))?, name.clone())?;
        broker.complete_io(&mut ftps::connect(link.host.parse()?, 8883)?)?;
        let chain = broker.peer_certificates().context("缺少可信的打印机证书")?;
        let conn = ClientConnection::new(tls::camera_config(&link.serial, chain)?, name)?;
        let socket = ftps::connect(link.host.parse()?, 6000)?;
        socket.set_read_timeout(Some(Duration::from_secs(8)))?;
        let mut t = Self {
            stream: StreamOwned::new(conn, socket),
            seq: 0,
            internal_download: false,
        };
        let mut login = [0u8; 16];
        login[..4].copy_from_slice(b"bblp");
        login[8..].copy_from_slice(link.password.as_bytes());
        t.send(LOGIN, &login)?;
        ensure!(
            t.recv(LOGIN)? == [0; 4],
            "机内文件服务拒绝登录，请核对局域网访问码和权限"
        );
        let setup = json!({"sequence":0,"mtype":12291,"req":{"t_av":1,"mtype":12289,"peer_t":3,"pid":"PrintDock","ver":"0.3.0"}});
        t.send(CTRL, &serde_json::to_vec(&setup)?)?;
        let reply: Value = serde_json::from_slice(&t.recv(CTRL)?)?;
        ensure!(
            reply["result"] == 0 && reply["sequence"] == 0,
            "机内文件会话未确认"
        );
        let mut allowed = false;
        t.read(7, json!({"peer":"studio","api_version":2}), |info, _| {
            allowed = info["allow_internal_model_download"] == true;
            Ok(())
        })?;
        t.internal_download = allowed;
        Ok(t)
    }

    fn send(&mut self, channel: u32, body: &[u8]) -> Result<()> {
        let mut packet = Vec::with_capacity(body.len() + 16);
        for n in [body.len() as u32, channel | 0x0100_0000, self.seq, 0] {
            packet.extend_from_slice(&n.to_le_bytes());
        }
        packet.extend_from_slice(body);
        self.stream.write_all(&packet)?;
        self.stream.flush()?;
        self.seq += 1;
        Ok(())
    }

    fn recv(&mut self, channel: u32) -> Result<Vec<u8>> {
        let mut header = [0u8; 16];
        self.stream.read_exact(&mut header)?;
        let size = u32::from_le_bytes(header[..4].try_into()?) as usize;
        // X2D/P3C set additional flags in the high byte on data frames.
        ensure!(
            header[4..7] == channel.to_le_bytes()[..3] && (1..=4 * 1024 * 1024).contains(&size),
            "机内文件响应格式错误"
        );
        let mut frame = vec![0u8; size];
        self.stream.read_exact(&mut frame)?;
        Ok(frame)
    }

    fn read(
        &mut self,
        cmd: u32,
        req: Value,
        mut accept: impl FnMut(&Value, &[u8]) -> Result<()>,
    ) -> Result<()> {
        ensure!(matches!(cmd, 1 | 4 | 7), "只允许获取机内切片文件和列表");
        let seq = self.seq;
        self.send(
            CTRL,
            &serde_json::to_vec(&json!({"mtype":12289,"sequence":seq,"cmdtype":cmd,"req":req}))?,
        )?;
        for _ in 0..65536 {
            let frame = self.recv(CTRL)?;
            let (meta, data) = if let Some(i) = frame.windows(2).position(|b| b == b"\n\n") {
                (&frame[..i], &frame[i + 2..])
            } else {
                (&frame[..], &[][..])
            };
            let reply: Value = serde_json::from_slice(meta)?;
            if reply["sequence"] != seq || reply["cmdtype"] != cmd {
                continue;
            }
            let result = reply["result"].as_u64().context("未收到文件请求结果")?;
            // BambuStudio STORAGE_UNAVAILABLE e.g. no external USB drive.
            if cmd == 1 && result == 17 {
                return Ok(());
            }
            ensure!(result <= 1, "设备拒绝文件请求（{result}）");
            accept(&reply["reply"], data)?;
            if result == 0 {
                return Ok(());
            }
        }
        anyhow::bail!("机内文件响应过长")
    }

    fn models(&mut self, internal: bool) -> Result<Vec<Entry>> {
        let mut req = json!({"type":"model","api_version":2,"notify":"DETAIL"});
        if internal {
            req["storage"] = json!("emmc");
        }
        let mut files = Vec::new();
        self.read(1, req, |resp, _| {
            for entry in resp["file_lists"].as_array().context("缺少设备文件列表")? {
                let raw = entry["path"].as_str().context("设备没有返回文件路径")?;
                let path = if internal {
                    let Some(name) = raw.strip_prefix("/userdata/model/") else {
                        continue;
                    };
                    format!("emmc/{name}")
                } else {
                    let Some(name) = raw.strip_prefix("/media/usb0/") else {
                        continue;
                    };
                    if name.starts_with("emmc/") {
                        continue;
                    }
                    name.to_owned()
                };
                if !supported(&path) {
                    continue;
                }
                let size = entry["size"].as_u64().context("设备没有返回文件大小")?;
                let modified = entry["time"].as_i64().filter(|n| *n > 0);
                files.push(Entry {
                    path,
                    size,
                    modified,
                });
                ensure!(files.len() <= 8192, "设备文件数量过多");
            }
            Ok(())
        })?;
        Ok(files)
    }

    fn download(&mut self, entry: &Entry, writer: &mut impl Write) -> Result<()> {
        let path = if let Some(name) = entry.path.strip_prefix("emmc/") {
            ensure!(
                self.internal_download,
                "固件允许列出内部文件，未授权下载或核验。请在机身重打，或将切片保存到 U 盘后刷新"
            );
            format!("/userdata/model/{name}")
        } else {
            format!("/media/usb0/{}", entry.path)
        };
        let mut offset = 0;
        let mut digest = Md5::new();
        let mut checksum = None;
        self.read(4, json!({"path":path}), |meta, data| {
            ensure!(
                meta["offset"] == offset
                    && meta["total"] == entry.size
                    && meta["size"] == data.len(),
                "机内文件分片不连续"
            );
            offset += data.len() as u64;
            ensure!(offset <= entry.size, "机内文件超出预期大小");
            digest.update(data);
            writer.write_all(data)?;
            if let Some(s) = meta["file_md5"].as_str() {
                checksum = Some(s.to_owned())
            }
            Ok(())
        })?;
        ensure!(
            offset == entry.size
                && checksum
                    .is_some_and(|s| s.eq_ignore_ascii_case(&format!("{:x}", digest.finalize()))),
            "机内文件下载不完整或校验失败"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> Entry {
        Entry {
            path: path.into(),
            size: 5,
            modified: None,
        }
    }

    #[test]
    fn existing_file_keeps_plate_ams_and_task_identity() -> Result<()> {
        for (path, native, url) in [
            (
                "cache/机械 件.gcode.3mf",
                false,
                "file:///sdcard/cache/机械 件.gcode.3mf",
            ),
            ("model/test.3mf", true, "file:///media/usb0/model/test.3mf"),
            (
                "emmc/history/plate 2.gcode.3mf",
                true,
                "file:///userdata/model/history/plate 2.gcode.3mf",
            ),
        ] {
            let mut payload = json!({"print":{"command":"project_file","subtask_name":"PrintDock-job","ams_mapping":[2,1]}});
            file(path).select(&mut payload, 7, native)?;
            let print = &payload["print"];
            assert_eq!(print["url"], url);
            assert_eq!(print["file"], path.rsplit('/').next().unwrap());
            assert_eq!(print["md5"], "from_sd_card");
            assert_eq!(print["param"], "Metadata/plate_7.gcode");
            assert_eq!(print["subtask_name"], "PrintDock-job");
            assert_eq!(print["ams_mapping"], json!([2, 1]));
        }
        Ok(())
    }

    #[test]
    fn invalid_or_unsupported_files_never_produce_a_start_payload() {
        for path in [
            "a\r\nNOOP.3mf",
            "../x.3mf",
            "/a.3mf",
            "a//b.3mf",
            "a\\b.3mf",
            "dir/%2F.3mf",
            "a?b.3mf",
            "x#p.3mf",
        ] {
            assert!(!supported(path));
        }
        let mut payload = json!({"print":{"command":"project_file"}});
        assert!(file("task.gcode").select(&mut payload, 1, true).is_err());
        assert!(
            file("emmc/bbl/sample.3mf")
                .select(&mut payload, 1, true)
                .is_err()
        );
        assert!(
            file("emmc/history/sample.3mf")
                .select(&mut payload, 1, false)
                .is_err()
        );
        assert!(file("part.3mf").select(&mut payload, 0, false).is_err());
        assert!(file("part.3mf").select(&mut json!({}), 1, false).is_err());
    }
}
