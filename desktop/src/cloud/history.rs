use super::{
    Api, Client, Duration, Json, Path, Policy, Shared, State, Value, blocking, credentials, err,
    json, valid_id,
};
use reqwest::Url;

pub(super) fn identifier(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) if n.is_u64() => Some(n.to_string()),
        _ => None,
    }
}

fn profile(row: &Value) -> Option<(String, String)> {
    if row["isDelete"] == true || row["isDelete"] == 1 {
        return None;
    }
    let profile = identifier(&row["profileId"])?;
    let model = identifier(&row["modelId"])?;
    if !profile.starts_with('0')
        && profile.len() <= 20
        && profile.bytes().all(|b| b.is_ascii_digit())
        && valid_id(&model, 100)
    {
        Some((profile, model))
    } else {
        None
    }
}

fn text(row: &Value, key: &str) -> Option<String> {
    let value = row[key].as_str()?.trim();
    if value.is_empty() || value.contains("://") {
        return None;
    }
    let value = if value.starts_with(['/', '\\']) || value.as_bytes().get(1) == Some(&b':') {
        value.rsplit(['/', '\\']).next()?
    } else {
        value
    };
    let value = match row["deviceId"].as_str().filter(|s| !s.is_empty()) {
        Some(serial) => value.replace(serial, "••••"),
        None => value.to_string(),
    };
    Some(value.chars().take(150).collect())
}

fn entry(row: &Value) -> Api<Value> {
    let id = identifier(&row["id"])
        .filter(|s| valid_id(s, 64))
        .ok_or_else(|| err(502, "云任务缺少有效编号。"))?;
    let name = text(row, "designTitle")
        .or_else(|| text(row, "title"))
        .unwrap_or_else(|| format!("云端任务 {id}"));
    let device = text(row, "deviceName").unwrap_or_else(|| "未提供设备名".to_string());
    let start = row["startTime"]
        .as_str()
        .ok_or_else(|| err(502, "云任务缺少时间。"))?;
    let start = chrono::DateTime::parse_from_rfc3339(start)
        .map(|time| time.to_rfc3339())
        .or_else(|_| {
            start
                .parse::<chrono::NaiveDateTime>()
                .map(|v| format!("{v:?}"))
        })
        .map_err(|_| err(502, "云任务时间无效。"))?;
    let plate = identifier(&row["plateIndex"]).and_then(|s| s.parse::<u32>().ok());
    Ok(
        json!({"id":id,"title":name,"start":start,"plate":plate,"device":device,"can_import":profile(row).is_some()}),
    )
}

fn tasks(client: &super::Bambu, token: &str) -> Api<Vec<Value>> {
    let mut data = client.get("/v1/user-service/my/tasks?limit=20", token)?;
    let malformed = || err(502, "拓竹云未返回任务列表。");
    let hits = data.get_mut("hits").ok_or_else(malformed)?.take();
    let mut hits: Vec<Value> = serde_json::from_value(hits).map_err(|_| malformed())?;
    hits.truncate(20);
    Ok(hits)
}

pub(super) async fn list(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Vec<Value>>> {
    blocking(move || {
        let (client, token) = credentials(&s, &id)?;
        let rows = tasks(&client, &token)?;
        Ok(Json(rows.iter().map(entry).collect::<Api<_>>()?))
    })
    .await
}

fn download_url(profile: &Value, pid: &str, mid: &str) -> Api<Url> {
    for (field, expected) in [("model_id", mid), ("profile_id", pid)] {
        if profile
            .get(field)
            .is_some_and(|v| identifier(v).as_deref() != Some(expected))
        {
            return Err(err(409, "云端工程与所选任务不一致。"));
        }
    }
    const HOSTS: [&str; 5] = [
        "model-file.bambulab.com",
        "model-file.bambulab.cn",
        "makerworld.bblmw.com",
        "public-cdn.bblmw.com",
        "or-cloud-upload-prod.s3.us-west-2.amazonaws.com",
    ];
    let blocked = || err(409, "云端没有受支持的 3MF 下载地址，请手动上传。");
    let raw = profile["url"].as_str().ok_or_else(blocked)?;
    let url = Url::parse(raw).map_err(|_| blocked())?;
    if url.scheme() != "https"
        || !HOSTS.contains(&url.host_str().ok_or_else(blocked)?)
        || url.password().is_some()
        || !url.username().is_empty()
        || url.port().is_some()
        || url.fragment().is_some()
        || raw.contains('\\')
        || raw.contains(char::is_whitespace)
        || url.path() == "/"
    {
        return Err(blocked());
    }
    Ok(url)
}

pub(super) async fn import(
    State(s): State<Shared>,
    Path((account, task)): Path<(String, String)>,
) -> Api<Json<Value>> {
    blocking(move || {
        let (client, token) = credentials(&s, &account)?;
        let rows = tasks(&client, &token)?;
        let row = rows
            .iter()
            .find(|v| identifier(&v["id"]).as_ref() == Some(&task))
            .ok_or_else(|| err(404, "当前账号最近的任务中找不到此记录，请刷新。"))?;
        let info = entry(row)?;
        let (pid, mid) = profile(row).ok_or_else(|| err(409, "该任务没有可用的模型记录。"))?;
        let data = client.get(
            &format!("/v1/iot-service/api/user/profile/{pid}?model_id={mid}"),
            &token,
        )?;
        let url = download_url(&data, &pid, &mid)?;
        // Never send Bambu login cookies or authorization headers to a file host.
        let unavailable = |_| err(502, "云端文件无法下载，链接可能已过期。");
        let cdn = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(300))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(unavailable)?;
        let file = cdn
            .get(url)
            .header("Accept-Encoding", "identity")
            .send()
            .map_err(unavailable)?;
        if file.status().as_u16() != 200 {
            return Err(err(502, "云端文件无法下载，链接可能已过期。"));
        }
        let name = info["title"]
            .as_str()
            .ok_or_else(|| err(502, "云端工程缺少标题。"))?
            .replace(
                |ch: char| ch.is_control() || r#"<>:"|?*/\"#.contains(ch),
                "_",
            );
        Ok(Json(crate::library::import(
            &s,
            &format!("{name} - {task}.3mf"),
            "cloud",
            file,
        )?))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_fields_are_redacted() {
        let mut row = json!({"id":581,"title":r"D:\source\盖子","profileId":789,"modelId":"US456",
            "deviceId":"PRIVATE", "deviceName":"Printer PRIVATE", "startTime":"2026-11-30T12:00:00Z",
            "cover":"https://private/file","plateIndex":2});
        let info = entry(&row).unwrap();
        assert_eq!(info["title"], "盖子");
        assert_eq!(info["id"], "581");
        assert_eq!(info["start"], "2026-11-30T12:00:00+00:00");
        assert_eq!(info["can_import"], true);
        assert!(!info.to_string().to_lowercase().contains("private"));
        row["modelId"] = json!("../../bad");
        assert!(profile(&row).is_none());
    }

    #[test]
    fn downloads_need_trusted_host_and_matching_profile() {
        let mut p = json!({"profile_id":7,"model_id":"AA","url":"https://model-file.bambulab.com/good.3mf?part=1"});
        assert!(download_url(&p, "7", "AA").is_ok());
        assert!(download_url(&p, "7", "AB").is_err());
        for url in [
            "http://model-file.bambulab.com/file",
            "https://model-file.bambulab.com.bad.com/file",
            "https://model-file.bambulab.com@bad.com/path",
            "https://127.0.0.1/admin",
            "https://example.com@model-file.bambulab.com/good.3mf",
        ] {
            p["url"] = json!(url);
            assert!(download_url(&p, "7", "AA").is_err());
        }
    }
}
