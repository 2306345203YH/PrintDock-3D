use anyhow::{Result, ensure};
use std::{
    collections::{BTreeSet, HashMap},
    ffi::OsString,
    io,
    mem::offset_of,
    net::Ipv4Addr,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCPROW_OWNER_PID as Row,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::AF_INET,
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
};

fn matches_process(pid: u32, studio: &Path) -> bool {
    // The process may have exited since the TCP snapshot, or be inaccessible.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return false;
    }
    let owner = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    let ok =
        unsafe { QueryFullProcessImageNameW(owner.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len) };
    ok != 0 && OsString::from_wide(&buf[..len as usize]).eq_ignore_ascii_case(studio.as_os_str())
}

fn collect(rows: &[Row], mut matches: impl FnMut(u32) -> bool) -> BTreeSet<Ipv4Addr> {
    let mut owners = HashMap::new();
    let mut hosts = BTreeSet::new();
    for r in rows {
        let ip = Ipv4Addr::from(r.dwRemoteAddr.to_ne_bytes());
        if r.dwState == MIB_TCP_STATE_ESTAB as u32
            && u16::from_be(r.dwRemotePort as u16) == 8883
            && super::local(ip.into())
            && !ip.is_loopback()
            && *owners
                .entry(r.dwOwningPid)
                .or_insert_with(|| matches(r.dwOwningPid))
        {
            hosts.insert(ip);
        }
    }
    hosts
}

// Local discovery hints only. The printer CA and exact serial still need verification.
pub(super) fn active_hosts() -> Result<BTreeSet<Ipv4Addr>> {
    let Some(studio) = super::studio() else {
        return Ok(BTreeSet::new());
    };
    let mut table = vec![0u32; 1024];
    loop {
        let mut size = u32::try_from(size_of_val(table.as_slice()))?;
        let status = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        match status {
            ERROR_INSUFFICIENT_BUFFER => {
                table.resize((size as usize).div_ceil(size_of::<u32>()), 0)
            }
            NO_ERROR => break,
            e => return Err(io::Error::from_raw_os_error(e as i32).into()),
        }
    }
    let count = table[0] as usize;
    let offset = offset_of!(MIB_TCPTABLE_OWNER_PID, table);
    ensure!(
        count <= (size_of_val(table.as_slice()) - offset) / size_of::<Row>(),
        "Windows TCP 表长度无效"
    );
    // The MIB header and each row consist solely of DWORD fields, aligned by Vec<u32>.
    const { assert!(align_of::<Row>() == align_of::<u32>()) }
    let rows =
        unsafe { std::slice::from_raw_parts(table.as_ptr().byte_add(offset).cast::<Row>(), count) };
    Ok(collect(rows, |pid| matches_process(pid, &studio)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_endpoints_and_accepts_multiple_studio_processes() {
        let row = |pid: u32, ip: [u8; 4]| Row {
            dwOwningPid: pid,
            dwRemoteAddr: u32::from_ne_bytes(ip),
            dwRemotePort: 8883u16.to_be().into(),
            dwState: MIB_TCP_STATE_ESTAB as u32,
            ..Row::default()
        };
        let a = row(1, [192, 168, 10, 22]);
        let b = row(2, [10, 0, 1, 4]);
        let rows = [
            a,
            a,
            b,
            row(3, [10, 0, 1, 5]),
            row(4, [127, 0, 0, 1]),
            row(5, [203, 0, 113, 2]),
            Row {
                dwState: 2,
                ..row(6, [10, 0, 1, 6])
            },
            Row {
                dwRemotePort: 990u16.to_be().into(),
                ..row(7, [10, 0, 1, 7])
            },
        ];
        let mut checked = Vec::new();
        let hosts = collect(&rows, |pid| {
            checked.push(pid);
            matches!(pid, 1 | 2)
        });
        assert_eq!(checked, [1, 2, 3]);
        assert_eq!(
            hosts,
            BTreeSet::from([Ipv4Addr::new(192, 168, 10, 22), Ipv4Addr::new(10, 0, 1, 4)])
        );
    }

    #[test]
    fn matches_only_the_complete_process_path() {
        let pid = std::process::id();
        let exe = std::env::current_exe().unwrap();
        assert!(matches_process(pid, &exe));
        assert!(!matches_process(pid, Path::new(exe.file_name().unwrap())));
    }
}
