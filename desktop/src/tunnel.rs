use std::env;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn command(dir: &Path, address: &str) -> io::Result<Command> {
    let ip = address
        .parse::<Ipv4Addr>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "服务器地址必须是 IPv4 地址"))?;
    let windows = env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到 Windows 系统目录"))?;
    let mut ssh = Command::new(PathBuf::from(windows).join(r"System32\OpenSSH\ssh.exe"));
    // Relative filenames avoid OpenSSH option expansion in paths containing spaces or '%'.
    ssh.current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .args(["-F", "none", "-4", "-NT", "-a", "-p", "22"]);
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "UserKnownHostsFile=known_hosts",
        "GlobalKnownHostsFile=none",
        "UpdateHostKeys=no",
        "IdentityFile=id_ed25519",
        "IdentitiesOnly=yes",
        "IdentityAgent=none",
        "ExitOnForwardFailure=yes",
        "ConnectTimeout=10",
        "ServerAliveInterval=30",
        "ServerAliveCountMax=3",
        "LogLevel=ERROR",
    ] {
        ssh.args(["-o", option]);
    }
    ssh.args(["-R", "127.0.0.1:18766:127.0.0.1:8766"])
        .arg(format!("printdock@{ip}"));
    Ok(ssh)
}

pub fn start(home: &Path, address: &str) -> io::Result<Child> {
    let dir = home.join(".local/remote");
    let mut ssh = command(&dir, address)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("tunnel.log"))?;
    ssh.stderr(log).spawn()
}

pub(crate) fn new_job() -> io::Result<OwnedHandle> {
    // Null security attributes keep the job handle out of the child's inherited handles.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

pub(crate) fn attach(job: &OwnedHandle, child: &mut Child) -> io::Result<()> {
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let err = io::Error::last_os_error();
        child.kill()?;
        child.wait()?;
        return Err(err);
    }
    Ok(())
}

fn run(home: &Path, ip: Ipv4Addr) -> io::Result<()> {
    let job = new_job()?;
    let mut child = start(home, &ip.to_string())?;
    attach(&job, &mut child)?;
    child.wait()?;
    Ok(())
}

pub fn supervise(state: crate::Shared) {
    let Some(remote) = state.remote.as_ref() else {
        return;
    };
    let (primary, backup) = (remote.ssh, remote.address);
    let home = state.home.clone();
    thread::spawn(move || {
        let mut address = primary;
        loop {
            let started = Instant::now();
            if let Err(err) = run(&home, address) {
                let path = home.join(".local/remote/tunnel.log");
                if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(log, "启动 SSH 隧道失败 {err}");
                }
            }
            address = if address == primary && started.elapsed() < Duration::from_secs(60) {
                backup
            } else {
                primary
            };
            thread::sleep(Duration::from_secs(5));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_job_stops_the_child_without_an_ssh_connection() -> io::Result<()> {
        let job = new_job()?;
        // sort.exe waits for EOF on the pipe. Keep stdin open until it is terminated.
        let mut child = Command::new(env::var("SystemRoot").unwrap() + r"\System32\sort.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        attach(&job, &mut child)?;
        assert!(child.try_wait()?.is_none());
        drop(job);
        for _ in 0..100 {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        child.kill()?;
        child.wait()?;
        panic!("dropping the job did not terminate the child")
    }

    #[test]
    fn rejects_non_ipv4_destinations() {
        for bad in ["host", "root@192.0.2.1", "192.0.2.1:22", "-p 80", "::1"] {
            let error = command(Path::new("."), bad).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn pins_identity_and_forwards_only_the_remote_listener() {
        let dir = Path::new(r"D:\Print Dock\.local\remote");
        let ssh = command(dir, "192.0.2.17").unwrap();
        assert_eq!(ssh.get_current_dir(), Some(dir));
        let args: Vec<_> = ssh.get_args().map(|a| a.to_str().unwrap()).collect();
        assert!(args.contains(&"StrictHostKeyChecking=yes"));
        assert!(args.contains(&"UserKnownHostsFile=known_hosts"));
        assert!(args.contains(&"IdentityFile=id_ed25519"));
        assert!(args.contains(&"ExitOnForwardFailure=yes"));
        assert!(args.ends_with(&[
            "-R",
            "127.0.0.1:18766:127.0.0.1:8766",
            "printdock@192.0.2.17"
        ]));
    }
}
