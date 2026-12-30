use super::{Shared, Value, json, mask};
use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use std::{collections::BTreeSet, env, fs, path::PathBuf, ptr};
use windows_sys::{
    Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
    core::w,
};

fn installed_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 32768];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // DisplayIcon contains the executable even for a custom install drive.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Bambu Studio"),
            w!("DisplayIcon"),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if code != 0 {
        return None;
    }
    let icon = String::from_utf16(&buf[..buf.iter().position(|v| *v == 0)?]).ok()?;
    let exe = PathBuf::from(icon.trim_end_matches(",0").trim_matches('"'));
    exe.parent().map(|p| p.to_owned())
}

pub fn studio() -> Option<PathBuf> {
    env::var_os("BAMBU_STUDIO_ROOT")
        .map(PathBuf::from)
        .into_iter()
        .chain(installed_dir())
        .chain([
            PathBuf::from(r"C:\Program Files\Bambu Studio"),
            PathBuf::from(r"C:\Program Files\BambuStudio"),
            PathBuf::from(r"C:\Program Files (x86)\Bambu Studio"),
        ])
        .filter(|p| p.is_absolute())
        .map(|root| root.join("bambu-studio.exe"))
        .find(|p| p.is_file())
}

fn root() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("APPDATA").context("未找到 Windows 用户配置目录。")?)
            .join("BambuStudio"),
    )
}

fn parse(bytes: &[u8]) -> Result<Value> {
    // Studio appends its own checksum after the root JSON object.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let data = Value::deserialize(&mut serde_json::Deserializer::from_slice(bytes))
        .context("Studio 配置无法解析。")?;
    ensure!(data.is_object(), "Studio 配置格式无效。");
    Ok(data)
}

pub fn studio_config() -> Result<Value> {
    let path = root()?.join("BambuStudio.conf");
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    parse(&fs::read(path)?)
}

pub(super) fn config(s: &Shared) -> Result<Value> {
    if s.isolated {
        return Ok(json!({}));
    }
    studio_config()
}

fn code(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.to_owned()),
        Value::Number(n) if n.is_u64() => Some(n.to_string()),
        _ => None,
    }
}

pub(super) fn saved_code(config: &Value, serial: &str) -> Option<(String, &'static str)> {
    if let Some(local) = code(&config["user_access_code"][serial]) {
        return Some((local, "LAN 绑定码"));
    }
    code(&config["access_code"][serial]).map(|c| (c, "保存访问码"))
}

pub(super) fn saved(config: &Value) -> BTreeSet<&str> {
    ["access_code", "user_access_code"]
        .into_iter()
        .filter_map(|field| config[field].as_object())
        .flat_map(|obj| obj.iter())
        .filter(|(serial, v)| !serial.is_empty() && code(v).is_some())
        .map(|(serial, _)| serial.as_str())
        .collect()
}

pub(super) fn bound(config: &Value, serial: &str) -> bool {
    code(&config["user_access_code"][serial]).is_some()
}

pub(super) fn inventory(s: &Shared) -> Result<Value> {
    let data = config(s)?;
    let saved = saved(&data);
    let db = s.db()?;
    let mut lookup = db.prepare(
        "SELECT host<>'',mqtt_connected FROM printers WHERE adapter='bambu' AND serial=?",
    )?;
    let mut devices = Vec::with_capacity(saved.len());
    for serial in saved {
        let known = lookup
            .query_row([serial], |row| {
                Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?))
            })
            .optional()?;
        devices.push(json!({
            "id":mask(serial),"model":crate::printer::machine_name(serial,""),"locally_bound":bound(&data,serial),
            "registered":known.is_some(),"saved_lan_endpoint":matches!(known,Some((true,_))),
            "online":matches!(known,Some((_,true)))
        }));
    }
    let app = &data["app"];
    let flag = |k: &str| {
        app[k] == true
            || app[k]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    };
    let exe = studio();
    let root = root()?;
    let plugin = (!s.isolated && root.join("plugins/bambu_networking.dll").is_file())
        || exe.as_ref().and_then(|p| p.parent()).is_some_and(|dir| {
            dir.join("plugin/bambu_networking.dll").is_file()
                || dir.join("plugins/bambu_networking.dll").is_file()
        });
    Ok(json!({
        "installed":exe.is_some(),"network_plugin":plugin,
        "config_present":!s.isolated && root.join("BambuStudio.conf").is_file(),
        "encrypted_engine_config_present":!s.isolated && root.join("BambuNetworkEngine.conf").is_file(),
        "saved_device_count":devices.len(),"local_binding_count":devices.iter().filter(|d|d["locally_bound"]==true).count(),
        "saved_devices":devices,
        "flags":{"multi_machine":flag("enable_multi_machine"),"ssl_mqtt":flag("enable_ssl_for_mqtt"),
            "ssl_ftp":flag("enable_ssl_for_ftp"),"networking_installed":plugin}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn studio_footer_and_binding_priority() {
        let data = parse(
            br#"{"access_code":{"AA":"old","BB":12},"user_access_code":{"AA":"new"}}
        # checksum footer"#,
        )
        .unwrap();
        assert_eq!(saved(&data).len(), 2);
        assert_eq!(saved_code(&data, "AA").unwrap().0, "new");
        assert_eq!(saved_code(&data, "BB").unwrap().0, "12");
        assert_eq!(saved_code(&data, "CC"), None);
        assert!(parse(br#"{"bad":"#).is_err());
    }
}
