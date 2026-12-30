use crate::Shared;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf, ptr, sync::Mutex};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

static LOCK: Mutex<()> = Mutex::new(());

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // DPAPI allocates the output with LocalAlloc. Copy before releasing that buffer.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        ensure!(
            ok != 0,
            "Windows 无法处理该凭据，请使用保存它的 Windows 用户登录"
        );
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}

pub fn decrypt(text: &str) -> Result<String> {
    let encrypted = STANDARD.decode(text.strip_prefix("dpapi:").context("凭据格式无效")?)?;
    Ok(String::from_utf8(dpapi(&encrypted, false)?)?)
}

fn credential_path(home: &std::path::Path, isolated: bool) -> PathBuf {
    let local = home.join(".local/credentials.dpapi.json");
    if !isolated && let Some(dir) = env::var_os("LOCALAPPDATA") {
        let existing = PathBuf::from(dir).join("TZZKPrinterControl/credentials.dpapi.json");
        if existing.is_file() {
            return existing;
        }
    }
    local
}

fn read(state: &Shared) -> Result<Value> {
    load(&credential_path(&state.home, state.isolated))
}

fn load(path: &std::path::Path) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(json!({"accounts":{},"printers":{},"adapter_keys":{}}));
    }
    let data: Value = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(data.is_object(), "本机凭据格式无效");
    Ok(data)
}

fn field<'a>(section: &str, entry: &'a mut Value) -> &'a mut Value {
    if section == "accounts" {
        &mut entry["token"]
    } else {
        entry
    }
}

pub fn secret(state: &Shared, section: &str, id: &str) -> Result<Option<Value>> {
    let _guard = LOCK.lock().unwrap();
    let mut entry = read(state)?[section][id].take();
    if entry.is_null() {
        return Ok(None);
    }
    let encrypted = field(section, &mut entry);
    let value = encrypted.as_str().context("凭据内容无效")?;
    if section != "adapter_keys" || !value.is_empty() {
        *encrypted = Value::String(decrypt(value)?);
    }
    Ok(Some(entry))
}

pub fn set_secret(state: &Shared, section: &str, id: &str, entry: Option<Value>) -> Result<()> {
    let _guard = LOCK.lock().unwrap();
    let mut data = read(state)?;
    if let Some(mut entry) = entry {
        let value = field(section, &mut entry);
        let plain = value.as_str().context("缺少凭据")?;
        if section != "adapter_keys" || !plain.is_empty() {
            *value = Value::String(format!(
                "dpapi:{}",
                STANDARD.encode(dpapi(plain.as_bytes(), true)?)
            ));
        }
        data[section][id] = entry;
    } else if let Some(items) = data[section].as_object_mut() {
        items.remove(id);
    }
    persist(state, &data)
}

fn persist(state: &Shared, data: &Value) -> Result<()> {
    let path = credential_path(&state.home, state.isolated);
    let tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(tmp.as_file(), data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

pub fn export_key(home: &std::path::Path, section: &str, id: &str) -> Result<String> {
    ensure!(
        matches!(section, "printers" | "adapter_keys"),
        "不允许导出此类凭据"
    );
    let data = load(&credential_path(home, false))?;
    let value = data[section][id].as_str().context("缺少对应的局域网凭据")?;
    if section == "adapter_keys" && value.is_empty() {
        return Ok(String::new());
    }
    decrypt(value)
}

pub fn protect(text: &str) -> Result<String> {
    Ok(format!(
        "dpapi:{}",
        STANDARD.encode(dpapi(text.as_bytes(), true)?)
    ))
}

pub fn import_keys(
    state: &Shared,
    keys: &[(&str, &str, &str)],
    tx: rusqlite::Transaction<'_>,
) -> Result<()> {
    let _guard = LOCK.lock().unwrap();
    let old = read(state)?;
    let mut data = old.clone();
    for &(section, id, plain) in keys {
        ensure!(
            matches!(section, "printers" | "adapter_keys") && data[section][id].is_null(),
            "存在同编号的本机凭据，已取消导入"
        );
        data[section][id] = if section == "adapter_keys" && plain.is_empty() {
            json!("")
        } else {
            json!(protect(plain)?)
        };
    }
    if !keys.is_empty() {
        persist(state, &data)?;
    }
    if let Err(err) = tx.commit() {
        if !keys.is_empty() {
            persist(state, &old)?;
        }
        return Err(err.into());
    }
    Ok(())
}

#[test]
fn windows_roundtrip() {
    let bytes = "打印机-测试".as_bytes();
    let sealed = dpapi(bytes, true).unwrap();
    assert_ne!(sealed, bytes);
    assert_eq!(dpapi(&sealed, false).unwrap(), bytes);
}
