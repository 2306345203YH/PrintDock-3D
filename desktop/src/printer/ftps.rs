use super::{Link, storage::Entry, tls};
use anyhow::{Context, Result, ensure};
use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    path::Path,
    sync::Arc,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn connect(host: IpAddr, port: u16) -> Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&SocketAddr::new(host, port), TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

fn response(reader: &mut impl BufRead) -> Result<(String, String)> {
    let mut limited = reader.take(16 * 1024);
    let mut line = String::new();
    loop {
        line.clear();
        limited.read_line(&mut line)?;
        ensure!(line.ends_with('\n'), "FTPS 响应不完整");
        if line.as_bytes().get(3) == Some(&b' ')
            && line.as_bytes()[..3].iter().all(u8::is_ascii_digit)
        {
            return Ok((line[..3].to_owned(), line[4..].trim().to_owned()));
        }
    }
}

fn reply(reader: &mut impl BufRead, allowed: &[&str]) -> Result<String> {
    let (code, message) = response(reader)?;
    ensure!(
        allowed.contains(&code.as_str()),
        "FTPS 请求未获确认（{code}）"
    );
    Ok(message)
}

fn login_reply(reader: &mut impl BufRead) -> Result<()> {
    let (code, _) = response(reader)?;
    match code.as_str() {
        "230" => Ok(()),
        "332" => anyhow::bail!(
            "文件服务要求额外的账号验证（FTPS 332），登录未完成。请核对机身当前的局域网访问码"
        ),
        _ => anyhow::bail!("文件服务未确认登录（FTPS {code}），请检查局域网权限及访问码"),
    }
}

fn passive_port(message: &str, ipv4: bool) -> Result<u16> {
    let fields = message
        .split_once('(')
        .and_then(|(_, body)| body.split_once(')'))
        .context("无效的 FTPS 被动端口")?
        .0;
    let port = if ipv4 {
        let parts: Vec<u8> = fields
            .split(',')
            .map(|v| v.trim().parse())
            .collect::<Result<_, _>>()?;
        ensure!(parts.len() == 6, "无效的 PASV 响应");
        u16::from_be_bytes([parts[4], parts[5]])
    } else {
        fields
            .strip_prefix("|||")
            .and_then(|s| s.strip_suffix('|'))
            .context("无效的 EPSV 响应")?
            .parse()?
    };
    ensure!(port > 0, "FTPS 端口无效");
    Ok(port)
}

type Stream = StreamOwned<ClientConnection, TcpStream>;
struct Session {
    control: BufReader<Stream>,
    config: Arc<rustls::ClientConfig>,
    server_name: ServerName<'static>,
    addr: IpAddr,
}

impl Session {
    fn login(link: &Link) -> Result<Self> {
        let addr: IpAddr = link.host.parse()?;
        let config = tls::config(Some(&link.serial))?;
        let server_name = ServerName::try_from(link.serial.clone())?;
        let session = ClientConnection::new(config.clone(), server_name.clone())?;
        let control = BufReader::new(StreamOwned::new(session, connect(addr, 990)?));
        let mut ftp = Self {
            control,
            config,
            server_name,
            addr,
        };
        reply(&mut ftp.control, &["220"])?;
        ftp.request("USER bblp", &["331"])?;
        ftp.write(&format!("PASS {}", link.password))?;
        login_reply(&mut ftp.control)?;
        for cmd in ["PBSZ 0", "PROT P", "TYPE I"] {
            ftp.request(cmd, &["200"])?;
        }
        Ok(ftp)
    }

    fn write(&mut self, cmd: &str) -> Result<()> {
        ensure!(!cmd.contains(['\r', '\n', '\0']), "无效的 FTPS 参数");
        write!(self.control.get_mut(), "{cmd}\r\n")?;
        self.control.get_mut().flush()?;
        Ok(())
    }

    fn request(&mut self, cmd: &str, allowed: &[&str]) -> Result<String> {
        self.write(cmd)?;
        reply(&mut self.control, allowed)
    }

    fn data(&mut self, cmd: &str) -> Result<Stream> {
        let passive = if self.addr.is_ipv4() {
            self.request("PASV", &["227"])?
        } else {
            self.request("EPSV", &["229"])?
        };
        // Ignore the PASV host and resume TLS with the authenticated control session.
        let socket = connect(self.addr, passive_port(&passive, self.addr.is_ipv4())?)?;
        self.request(cmd, &["125", "150"])?;
        Ok(StreamOwned::new(
            ClientConnection::new(self.config.clone(), self.server_name.clone())?,
            socket,
        ))
    }

    fn list(&mut self, dir: &str) -> Result<Vec<u8>> {
        self.request(&format!("CWD /{dir}"), &["250"])?;
        let mut data = self.data("LIST")?;
        let mut bytes = Vec::new();
        let mut input = (&mut data).take(4 * 1024 * 1024);
        if let Err(e) = input.read_to_end(&mut bytes)
            && e.kind() != io::ErrorKind::UnexpectedEof
        {
            return Err(e.into());
        }
        ensure!(input.limit() > 0, "设备文件目录过大");
        // vsFTPd waits for the data-channel TLS close before confirming LIST.
        data.conn.send_close_notify();
        data.flush()?;
        drop(data);
        reply(&mut self.control, &["226", "250"])?;
        Ok(bytes)
    }

    fn retrieve(&mut self, path: &str, size: u64, file: &mut impl Write) -> Result<()> {
        let mut data = self.data(&format!("RETR {path}"))?.take(size);
        ensure!(io::copy(&mut data, file)? == size, "设备切片下载不完整");
        let mut data = data.into_inner();
        data.conn.send_close_notify();
        data.flush()?;
        drop(data);
        reply(&mut self.control, &["226", "250"])?;
        ensure!(
            self.request(&format!("SIZE {path}"), &["213"])?
                .parse::<u64>()?
                == size,
            "设备切片大小已改变，请重试"
        );
        Ok(())
    }
}

fn listing_line(line: &str) -> Option<(bool, &str, u64)> {
    let directory = match line.as_bytes().first()? {
        b'd' => true,
        b'-' => false,
        _ => return None,
    };
    let mut rest = line;
    let mut size = None;
    for n in 0..8 {
        let (field, tail) = rest.trim_start().split_once(' ')?;
        if n == 4 {
            size = field.parse().ok();
        }
        rest = tail;
    }
    Some((directory, rest, size?))
}

pub(super) fn list(link: &Link) -> Result<Vec<Entry>> {
    let mut ftp = Session::login(link)?;
    let mut dirs = vec![String::new()];
    let mut files = Vec::new();
    let mut index = 0;
    while index < dirs.len() {
        let dir = dirs[index].clone();
        index += 1;
        for raw in ftp.list(&dir)?.split(|&b| b == b'\n') {
            let Ok(line) = std::str::from_utf8(raw) else {
                continue;
            };
            let Some((is_dir, name, size)) = listing_line(line.trim_end_matches('\r')) else {
                continue;
            };
            if !super::storage::safe_name(name) {
                continue;
            }
            let path = if dir.is_empty() {
                name.to_owned()
            } else {
                format!("{dir}/{name}")
            };
            if is_dir {
                if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "cache" | "model" | "models" | "gcodes" | "print"
                ) && dir.is_empty()
                    && !dirs.contains(&path)
                {
                    dirs.push(path);
                }
            } else if super::storage::supported(&path) {
                files.push(Entry {
                    path,
                    size,
                    modified: None,
                });
            }
        }
    }
    Ok(files)
}

pub(super) fn read(link: &Link, entry: &Entry, file: &mut impl Write) -> Result<()> {
    let mut ftp = Session::login(link)?;
    let path = format!("/{}", entry.path);
    let size = ftp
        .request(&format!("SIZE {path}"), &["213"])?
        .parse::<u64>()?;
    ensure!(size == entry.size, "设备切片已变化，请刷新文件列表");
    ftp.retrieve(&path, size, file)
}

pub(super) fn upload(link: &Link, path: &Path, name: &str) -> Result<()> {
    let mut source = File::open(path)?;
    let size = source.metadata()?.len();
    ensure!(size > 0, "切片文件为空");
    let mut ftp = Session::login(link)?;
    {
        let mut data = ftp.data(&format!("STOR {name}"))?;
        let bytes = io::copy(&mut source, &mut data)?;
        ensure!(bytes == size, "切片上传长度不符");
        data.conn.send_close_notify();
        data.flush()?;
        // Let the server consume the final TLS records before Windows closes the socket.
        data.sock.shutdown(std::net::Shutdown::Write)?;
        reply(&mut ftp.control, &["226", "250"])?;
    }
    let received = ftp
        .request(&format!("SIZE {name}"), &["213"])?
        .parse::<u64>()?;
    ensure!(received == size, "打印机文件大小校验失败");
    Ok(())
}

pub(super) fn download(
    link: &Link,
    paths: &[String],
    work: &Path,
    no_media: bool,
) -> Result<std::path::PathBuf> {
    let mut ftp = Session::login(link)?;
    let mut selected = None;
    for path in paths {
        ftp.write(&format!("SIZE {path}"))?;
        let (code, value) = response(&mut ftp.control)?;
        match code.as_str() {
            "550" => continue,
            "213" => {
                ensure!(
                    selected.is_none(),
                    "设备存在多个同名切片，无法唯一确认当前任务"
                );
                let size = value.parse::<u64>().context("设备文件大小无效")?;
                ensure!(
                    (1..=512 * 1024 * 1024).contains(&size),
                    "设备切片为空或超过 512 MiB"
                );
                selected = Some((path, size));
            }
            _ => anyhow::bail!("设备无法确认切片大小（{code}）"),
        }
    }
    let (path, size) = selected.context(if no_media {
        "设备未检测到外置存储，FTPS 无法读取内部切片，请导入本机切片文件"
    } else {
        "设备外置存储中没有匹配当前任务的切片，请导入本机切片文件"
    })?;
    let output = work.join(if path.to_ascii_lowercase().ends_with(".3mf") {
        "task.gcode.3mf"
    } else {
        "task.gcode"
    });
    let mut file = File::create_new(&output)?;
    ftp.retrieve(path, size, &mut file)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_preserves_filename_spaces_and_ignores_links() {
        assert_eq!(
            listing_line("-rw-r--r--    1 0  0  2034 Dec  8 08:18 机械  零件.gcode.3mf"),
            Some((false, "机械  零件.gcode.3mf", 2034))
        );
        assert_eq!(
            listing_line("drwxr-xr-x    2 0 0 4096 Feb 20  2024 cache"),
            Some((true, "cache", 4096))
        );
        assert!(listing_line("lrwxr-xr-x 1 0 0 12 Feb 20  2024 alias -> task.3mf").is_none());
        assert!(listing_line("-rw-r--r-- malformed").is_none());
    }

    #[test]
    fn passive_ignores_redirect_and_rejects_invalid_ports() {
        assert_eq!(
            passive_port("Entering passive mode (203,0,113,1,202,10)", true).unwrap(),
            51722
        );
        assert_eq!(passive_port("(|||54321|)", false).unwrap(), 54321);
        assert!(passive_port("(1,2,3,4,256,0)", true).is_err());
        assert!(passive_port("(1,2,3,4,0,0)", true).is_err());
    }

    #[test]
    fn login_requires_confirmation_and_never_echoes_account_details() {
        assert!(login_reply(&mut &b"230 OK\r\n"[..]).is_ok());
        for line in ["332 \r\n", "332 private\r\n", "530 private\r\n"] {
            let err = login_reply(&mut line.as_bytes()).unwrap_err().to_string();
            assert!(err.contains(&line[..3]));
            assert!(!err.contains("private"));
        }
    }

    #[test]
    fn rejects_failed_or_truncated_transfers_without_echoing_secrets() {
        assert!(reply(&mut &b"226 incomplete"[..], &["226"]).is_err());
        let err = reply(&mut &b"530 private\r\n"[..], &["230"]).unwrap_err();
        assert!(!err.to_string().contains("private"));
        assert_eq!(
            reply(&mut &b"220-first\r\n220 ready\r\n"[..], &["220"]).unwrap(),
            "ready"
        );
    }
}
