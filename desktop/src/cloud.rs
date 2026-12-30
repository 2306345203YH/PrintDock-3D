//! Bambu account sessions, device ownership and local HTTP printers.

mod history;
mod local;
pub use local::{
    camera_frame, command, print_file, send_u1, start_http, stop_http, stored, task, u1_ready,
    with_light,
};

use crate::{Api, ApiError, Shared, now, printer, secret, set_secret};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    blocking::{Client, RequestBuilder, Response as HttpResponse},
    redirect::Policy,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub struct Cloud {
    sessions: Mutex<HashMap<String, Pending>>,
    polls: Mutex<HashMap<String, mpsc::Sender<()>>>,
    u1_sending: Mutex<HashSet<std::net::SocketAddr>>,
    accounts: Mutex<()>,
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/bambu/login", post(login))
        .route("/api/bambu/verify", post(verify))
        .route("/api/bambu/link-printer", post(link_printer))
        .route("/api/accounts/{id}/refresh", post(refresh))
        .route("/api/accounts/{id}", delete(remove))
        .route("/api/accounts/{id}/history", get(history::list))
        .route(
            "/api/accounts/{id}/history/{task}/import",
            post(history::import),
        )
        .route("/api/printers/http-adapter", post(local::add))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Api<T> + Send + 'static) -> Api<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError(500, "后台请求中断。".into()))?
}

fn err(status: u16, detail: &str) -> ApiError {
    ApiError(status, detail.into())
}

fn bbl_base(region: &str) -> Api<&'static str> {
    match region {
        "China" => Ok("https://api.bambulab.cn"),
        "AsiaPacific" | "Europe" | "NorthAmerica" | "Other" => Ok("https://api.bambulab.com"),
        _ => Err(err(400, "未知的拓竹账号区域。")),
    }
}

struct Bambu {
    http: Client,
    base: String,
    site: String,
}

fn checked(response: HttpResponse) -> Api<HttpResponse> {
    match response.status().as_u16() {
        200..=299 => Ok(response),
        401 | 403 => Err(err(403, "拓竹云拒绝访问，请核对账号授权或重新登录。")),
        429 => Err(err(429, "拓竹云暂时限流，请稍后重试。")),
        code => Err(ApiError(502, format!("拓竹云请求失败（HTTP {code}）。"))),
    }
}

fn send(request: RequestBuilder) -> Api<HttpResponse> {
    request
        .send()
        .map_err(|_| err(502, "无法连接拓竹云，请检查网络。"))
}

fn decode(response: HttpResponse) -> Api<Value> {
    response
        .json()
        .map_err(|_| err(502, "拓竹云响应格式无法识别。"))
}

fn login_response(response: HttpResponse, action: &str) -> Api<HttpResponse> {
    let status = response.status().as_u16();
    let challenge = response
        .headers()
        .get("cf-mitigated")
        .is_some_and(|v| v == "challenge");
    if challenge || matches!(status, 403 | 418) {
        // A generic refusal is not necessarily a CAPTCHA. Never return the
        // upstream page or challenge payload to the local client.
        let body = response
            .text()
            .map_err(|_| err(502, "无法读取拓竹云登录响应。"))?
            .to_ascii_lowercase();
        if challenge
            || [
                "captcha",
                "robot",
                "challenges.cloudflare.com",
                "<title>请稍候",
            ]
            .iter()
            .any(|v| body.contains(v))
        {
            return Err(ApiError(
                403,
                format!(
                    "拓竹云在{action}时要求人机验证（HTTP {status}）。请在拓竹官方登录页完成验证，稍后再试。"
                ),
            ));
        }
        return Err(ApiError(
            403,
            format!(
                "拓竹云拒绝{action}（HTTP {status}），请检查账号区域或通过拓竹官方登录页核对登录状态。"
            ),
        ));
    }
    match status {
        400 | 401 => Err(ApiError(
            status,
            format!("拓竹云未接受{action}请求（HTTP {status}），请核对账号或验证码。"),
        )),
        429 => Err(err(
            429,
            "拓竹云请求过于频繁，请稍后再试，勿连续发送验证码。",
        )),
        _ => checked(response),
    }
}

fn login_account(raw: &str, region: &str) -> Api<String> {
    let account = raw.trim();
    if !(3..=200).contains(&account.len()) {
        return Err(err(400, "请填写邮箱或手机号。"));
    }
    if account.contains('@') {
        return Ok(account.to_owned());
    }
    if region != "China" {
        return Err(err(400, "手机号登录请选择中国大陆，其他地区请使用邮箱。"));
    }
    let digits = account.replace([' ', '-'], "");
    let phone = digits
        .strip_prefix("+86")
        .or_else(|| digits.strip_prefix("0086"))
        .or_else(|| digits.strip_prefix("86"))
        .unwrap_or(&digits);
    if phone.len() != 11 || !phone.starts_with('1') || !phone.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err(400, "请填写 11 位中国大陆手机号，支持 +86 前缀。"));
    }
    Ok(phone.to_owned())
}

impl Bambu {
    fn new(region: &str) -> Api<Self> {
        let base = bbl_base(region)?;
        let mut headers = HeaderMap::new();
        for (k, v) in [
            ("x-bbl-client-name", "PrintDock"),
            ("x-bbl-client-type", "homeautomation"),
            ("x-bbl-client-version", "01.00.00.00"),
            (
                "x-bbl-language",
                if region == "China" { "zh-CN" } else { "en-US" },
            ),
            ("accept", "application/json"),
        ] {
            headers.insert(k, axum::http::HeaderValue::from_static(v));
        }
        let http = Client::builder()
            .user_agent("PrintDock/0.3")
            .default_headers(headers)
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .cookie_store(true)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| err(500, "无法初始化拓竹云连接。"))?;
        let site = if region == "China" {
            "https://bambulab.cn"
        } else {
            "https://bambulab.com"
        };
        Ok(Self {
            http,
            base: base.to_owned(),
            site: site.to_owned(),
        })
    }

    fn get(&self, path: &str, token: &str) -> Api<Value> {
        decode(checked(send(
            self.http
                .get(format!("{}{path}", self.base))
                .bearer_auth(token),
        )?)?)
    }

    fn login(&self, body: Value) -> Api<Value> {
        let response = send(
            self.http
                .post(format!("{}/v1/user-service/user/login", self.base))
                .json(&body),
        )?;
        if response.status().as_u16() == 400 {
            return decode(response);
        }
        decode(login_response(response, "登录")?)
    }

    fn request_code(&self, account: &str) -> Api<()> {
        // Use one regional API session for delivery and verification. The
        // website's /api/ route requires an interactive browser session.
        let (route, field, action) = if account.contains('@') {
            ("sendemail/code", "email", "发送邮箱验证码")
        } else {
            ("sendsmscode", "phone", "发送短信验证码")
        };
        let request = self
            .http
            .post(format!("{}/v1/user-service/user/{route}", self.base))
            .json(&json!({(field): account, "type":"codeLogin"}));
        let reply = login_response(send(request)?, action)?;
        if reply.status().as_u16() == 204 || reply.content_length() == Some(0) {
            return Ok(());
        }
        let body = decode(reply)?;
        if !body.is_object()
            || body["success"] == false
            || body.get("code").is_some_and(|code| {
                !matches!(code.as_i64(), Some(0 | 200)) && code != "0" && code != "200"
            })
            || !body["error"].is_null() && body["error"] != ""
        {
            return Err(ApiError(
                400,
                format!("拓竹云未确认{action}，请核对账号与地区后稍候再试。"),
            ));
        }
        Ok(())
    }

    fn verify_tfa(&self, key: &str, code: &str) -> Api<String> {
        let csrf = login_response(
            send(self.http.get(format!("{}/api/csrf", self.site)))?,
            "发起双重验证",
        )?;
        let cookie = csrf
            .cookies()
            .find(|c| c.name() == "bbl_csrf_token")
            .ok_or_else(|| err(502, "无法发起双重验证，请尝试邮箱验证码登录。"))?;
        let response = login_response(
            send(
                self.http
                    .post(format!("{}/api/sign-in/tfa", self.site))
                    .header("x-bbl-csrf-token", cookie.value())
                    .json(&json!({"tfaKey":key,"tfaCode":code})),
            )?,
            "双重验证",
        )?;
        let token = response
            .cookies()
            .find(|c| c.name() == "token" && !c.value().is_empty())
            .map(|c| c.value().to_owned());
        if let Some(token) = token {
            return Ok(token);
        }
        access_token(&decode(response)?)
    }

    fn devices(&self, token: &str) -> Api<Vec<Device>> {
        parse_devices(self.get("/v1/iot-service/api/user/bind", token)?)
    }
}

fn valid_id(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn access_token(data: &Value) -> Api<String> {
    data["accessToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            err(
                400,
                match data["code"].as_i64() {
                    Some(1) => "验证码已过期，请重新发送。",
                    Some(2) => "验证码不正确。",
                    _ => "登录失败，请检查账号、密码或验证码。",
                },
            )
        })
}

fn username(token: &str) -> Option<String> {
    // Read the MQTT username only. Device access is checked by the authenticated bind API.
    let mut parts = token.split('.');
    let payload = URL_SAFE_NO_PAD
        .decode(parts.nth(1)?.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    claims["username"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[derive(Deserialize)]
struct Login {
    email: String,
    region: String,
    login_method: Option<String>,
    password: Option<String>,
}

struct Pending {
    client: Bambu,
    email: String,
    region: String,
    tfa: Option<String>,
    created: Instant,
}

impl Pending {
    fn live(&self) -> bool {
        self.created.elapsed() < Duration::from_secs(1800)
    }

    fn require_tfa(&mut self, data: &Value) -> Api<()> {
        let key = data["tfaKey"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err(502, "双重验证信息缺失。"))?;
        self.tfa = Some(key.to_owned());
        Ok(())
    }

    fn challenge(&self) -> Json<Value> {
        let (challenge, message) = if self.tfa.is_some() {
            ("two_factor", "请输入拓竹验证器验证码。")
        } else if self.email.contains('@') {
            ("email_code", "请输入拓竹发送的邮箱验证码。")
        } else {
            ("sms_code", "请输入拓竹发送到手机的短信验证码。")
        };
        Json(json!({"challenge":challenge,"message":message}))
    }

    fn verify_code(&mut self, code: &str) -> Api<Option<String>> {
        if let Some(key) = &self.tfa {
            return self.client.verify_tfa(key, code).map(Some);
        }
        let data = self
            .client
            .login(json!({"account":self.email,"code":code}))?;
        if data["loginType"] == "tfa" {
            self.require_tfa(&data)?;
            return Ok(None);
        }
        access_token(&data).map(Some)
    }
}

// The HTTPS proxy intentionally strips cookies. Bind phone challenges to the
// current verified grant, keeping the desktop's HttpOnly session independent.
pub(crate) fn phone_challenge(s:&Shared,headers:&HeaderMap)->Option<String>{
    if !s.mobile.authorized(headers){return None;}
    let token=headers.get("x-printdock-mobile")?;
    Some(format!("phone-{}",Uuid::new_v5(&Uuid::NAMESPACE_URL,token.as_bytes())))
}
async fn login(State(s): State<Shared>, headers: HeaderMap, Json(body): Json<Login>) -> Api<Response> {
    let phone=phone_challenge(&s,&headers);
    blocking(move || {
        let email = login_account(&body.email, &body.region)?;
        let client = Bambu::new(&body.region)?;
        let mut session = Pending {
            client,
            email,
            region: body.region,
            tfa: None,
            created: Instant::now(),
        };
        match body.login_method.as_deref().unwrap_or("password") {
            "code" => session.client.request_code(&session.email)?,
            "password" => {
                let password = body
                    .password
                    .filter(|v| !v.is_empty() && v.len() <= 500)
                    .ok_or_else(|| err(400, "请填写密码。"))?;
                let data = session
                    .client
                    .login(json!({"account":session.email,"password":password,"apiError":""}))?;
                match data["loginType"].as_str() {
                    Some("verifyCode") => (),
                    Some("tfa") => session.require_tfa(&data)?,
                    _ => return finish(&s, &session, access_token(&data)?),
                }
            }
            _ => return Err(err(400, "请选择登录方式。")),
        }
        let challenge = session.challenge();
        let paired=phone.is_some();
        let sid = phone.unwrap_or_else(||Uuid::new_v4().simple().to_string());
        let mut sessions = s.cloud.sessions.lock().unwrap();
        sessions.retain(|_, p| p.live());
        sessions.insert(sid.clone(), session);
        if paired {return Ok(challenge.into_response());}
        let cookie =
            format!("pc_sid={sid}; Max-Age=1800; Path=/api/bambu; HttpOnly; SameSite=Strict");
        Ok(([(header::SET_COOKIE, cookie)], challenge).into_response())
    })
    .await
}

#[derive(Deserialize)]
struct Verification {
    code: String,
}

async fn verify(
    State(s): State<Shared>,
    headers: HeaderMap,
    Json(input): Json<Verification>,
) -> Api<Response> {
    let expired = || err(400, "登录会话已过期，请重新登录。");
    let sid = phone_challenge(&s,&headers).or_else(||headers
        .get(header::COOKIE)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.split(';').find_map(|f| f.trim().strip_prefix("pc_sid=")))
        .filter(|v|v.len()==32&&v.bytes().all(|c|c.is_ascii_hexdigit()))
        .map(str::to_owned)).ok_or_else(expired)?;
    let code = input.code.trim().to_string();
    if !(4..=20).contains(&code.len()) {
        return Err(err(400, "请填写验证码。"));
    }
    blocking(move || {
        let mut session = s
            .cloud
            .sessions
            .lock()
            .unwrap()
            .remove(&sid)
            .filter(Pending::live)
            .ok_or_else(expired)?;
        let result = match session.verify_code(&code) {
            Ok(Some(token)) => return finish(&s, &session, token),
            Ok(None) => Ok(session.challenge().into_response()),
            Err(e) => Err(e),
        };
        s.cloud.sessions.lock().unwrap().insert(sid, session);
        result
    })
    .await
}

fn finish(s: &Shared, p: &Pending, token: String) -> Api<Response> {
    let devices = p.client.devices(&token)?;
    let uid = if let Some(user) = username(&token) {
        user
    } else {
        let info = p
            .client
            .get("/v1/design-user-service/my/preference", &token)?;
        let id =
            history::identifier(&info["uid"]).ok_or_else(|| err(502, "拓竹云未返回用户编号。"))?;
        format!("u_{id}")
    };
    let id = dns_uuid(&p.email);
    let _guard = s.cloud.accounts.lock().unwrap();
    let mut db = s.db()?;
    let tx = db.transaction()?;
    tx.execute("INSERT INTO accounts(id,email,uid,region,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)
        ON CONFLICT(id) DO UPDATE SET email=excluded.email,uid=excluded.uid,region=excluded.region,updated_at=excluded.updated_at",
        params![id,p.email,uid,p.region,now()])?;
    let changes = reconcile(&tx, &id, &devices)?;
    set_secret(
        s,
        "accounts",
        &id,
        Some(json!({"email":p.email,"region":p.region,"username":uid,"token":token})),
    )?;
    tx.commit()?;
    changes.apply(s)?;
    Ok((
        [(
            header::SET_COOKIE,
            "pc_sid=; Max-Age=0; Path=/api/bambu; HttpOnly; SameSite=Strict",
        )],
        Json(
            json!({"ok":true,"account":{"id":id,"email":p.email,"uid":uid,"region":p.region},
            "message":"账号已连接，设备已同步。"}),
        ),
    )
        .into_response())
}

fn dns_uuid(name: &str) -> String {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, name.to_lowercase().as_bytes()).to_string()
}

#[derive(Deserialize)]
struct Device {
    dev_id: String,
    name: Option<String>,
    dev_product_name: Option<String>,
    dev_model_name: Option<String>,
}

fn parse_devices(mut data: Value) -> Api<Vec<Device>> {
    let malformed = || err(502, "无法识别设备清单，原有记录保持不变。");
    let rows = data.get_mut("devices").ok_or_else(malformed)?.take();
    let devices: Vec<Device> = serde_json::from_value(rows).map_err(|_| malformed())?;
    if devices.iter().any(|d| {
        d.dev_id.is_empty()
            || d.dev_id.len() > 64
            || !d.dev_id.bytes().all(|b| b.is_ascii_alphanumeric())
    }) {
        return Err(err(502, "账号设备编号无效，原有记录保持不变。"));
    }
    Ok(devices)
}

#[derive(Default)]
struct Changes {
    stop: Vec<String>,
    start: Vec<String>,
}

impl Changes {
    fn apply(self, s: &Shared) -> Result<()> {
        for id in self.stop {
            printer::stop(s, &id);
        }
        for id in self.start {
            printer::start(s, &id)?;
        }
        Ok(())
    }
}

// Only cloud-only devices can be removed or reconnected by an account sync.
fn reconcile(db: &Connection, account: &str, devices: &[Device]) -> Result<Changes> {
    let mut stmt = db.prepare("SELECT printer_id FROM account_printers WHERE account_id=?")?;
    let mut previous: HashSet<String> = stmt
        .query_map([account], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changes = Changes::default();
    for device in devices {
        let id = dns_uuid(&device.dev_id);
        previous.remove(&id);
        let model = device
            .dev_product_name
            .as_deref()
            .or(device.dev_model_name.as_deref())
            .unwrap_or("Bambu Lab");
        let name = device
            .name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(model)
            .replace(&device.dev_id, "••••");
        let host: String = db.query_row("INSERT INTO printers
                (id,serial,name,model,source,adapter,account_id,firmware_control,created_at,updated_at)
                VALUES (?1,?2,?3,?4,'bambu_cloud','bambu',?5,0,?6,?6)
                ON CONFLICT(id) DO UPDATE SET source='bambu_cloud',account_id=excluded.account_id,
                    name=CASE WHEN host='' THEN excluded.name ELSE name END,
                    model=CASE WHEN host='' THEN excluded.model ELSE model END,
                    updated_at=excluded.updated_at RETURNING host",
            params![id,device.dev_id,name,model,account,now()], |row| row.get(0))?;
        db.execute(
            "INSERT OR IGNORE INTO account_printers(account_id,printer_id) VALUES(?,?)",
            params![account, id],
        )?;
        if host.is_empty() {
            // Account inventory is a snapshot. Wait for fresh device telemetry
            // on the new subscription before advertising live availability.
            printer::unavailable(db, &id, "等待设备上报", "")?;
            changes.start.push(id)
        }
    }
    for id in previous {
        db.execute(
            "DELETE FROM account_printers WHERE account_id=? AND printer_id=?",
            params![account, id],
        )?;
        let Some((host,other)) = db.query_row("UPDATE printers SET account_id=
              (SELECT account_id FROM account_printers WHERE printer_id=?1 ORDER BY account_id LIMIT 1)
              WHERE id=?1 AND account_id=?2 RETURNING host,account_id",params![id,account],
              |row| Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?))).optional()? else {continue};
        if host.is_empty() {
            changes.stop.push(id.clone());
            if other.is_some() {
                changes.start.push(id)
            } else {
                db.execute(
                    "DELETE FROM printers WHERE id=? AND account_id IS NULL AND host=''",
                    [id],
                )?;
            }
        } else if other.is_none() {
            db.execute("UPDATE printers SET source='lan' WHERE id=?", [id])?;
        }
    }
    Ok(changes)
}

fn credentials(s: &Shared, id: &str) -> Api<(Bambu, String)> {
    if !s.db()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(err(404, "账号不存在。"));
    }
    let entry = secret(s, "accounts", id)?.ok_or_else(|| err(404, "账号未授权，请重新登录。"))?;
    let region = entry["region"].as_str().context("账号地区缺失。")?;
    let token = entry["token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("账号授权失效。")?;
    Ok((Bambu::new(region)?, token.to_owned()))
}

async fn refresh(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Value>> {
    blocking(move || {
        let (client, token) = credentials(&s, &id)?;
        let devices = client.devices(&token)?;
        let _guard = s.cloud.accounts.lock().unwrap();
        let mut db = s.db()?;
        let tx = db.transaction()?;
        if tx.execute(
            "UPDATE accounts SET updated_at=? WHERE id=?",
            params![now(), id],
        )? == 0
        {
            return Err(err(404, "账号不存在。"));
        }
        let changes = reconcile(&tx, &id, &devices)?;
        tx.commit()?;
        changes.apply(&s)?;
        Ok(Json(json!({"ok":true})))
    })
    .await
}

async fn remove(State(s): State<Shared>, Path(id): Path<String>) -> Api<Json<Value>> {
    blocking(move || {
        let _guard = s.cloud.accounts.lock().unwrap();
        let mut db = s.db()?;
        let tx = db.transaction()?;
        let changes = reconcile(&tx, &id, &[])?;
        if tx.execute("DELETE FROM accounts WHERE id=?", [&id])? == 0 {
            return Err(err(404, "账号不存在。"));
        }
        set_secret(&s, "accounts", &id, None)?;
        tx.commit()?;
        changes.apply(&s)?;
        Ok(Json(json!({"ok":true})))
    })
    .await
}

#[derive(Deserialize)]
struct Link {
    printer_id: String,
    host: String,
    access_code: String,
}

async fn link_printer(State(s): State<Shared>, Json(body): Json<Link>) -> Api<Json<Value>> {
    blocking(move || {
        let (serial,name,model): (String,String,String) = s.db()?.query_row(
            "SELECT serial,name,model FROM printers WHERE id=? AND adapter='bambu' AND account_id IS NOT NULL",
            [&body.printer_id],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?
            .ok_or_else(|| err(404,"请先同步账号设备。"))?;
        crate::bind(&s,body.host.trim(),&serial,&body.access_code,&name,&model)?;
        Ok(Json(json!({"ok":true,"message":"已保存本地连接信息，正在连接 MQTT。"})))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    fn local_login() -> (Pending, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut client = Bambu::new("China").unwrap();
        client.base = base.clone();
        client.site = base;
        let pending = Pending {
            client,
            email: "13800000000".into(),
            region: "China".into(),
            tfa: None,
            created: Instant::now(),
        };
        (pending, listener)
    }

    fn exchange(
        listener: &TcpListener,
        route: &str,
        expected: Option<Value>,
        status: u16,
        extra: &str,
        reply: &str,
    ) -> String {
        let mut stream = listener.accept().unwrap().0;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut input = BufReader::new(&stream);
        let mut headers = String::new();
        let mut size = 0;
        for line in input.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                size = n.parse().unwrap();
            }
            headers.push_str(&line);
            headers.push('\n');
        }
        assert!(
            headers.starts_with(&format!("{route} HTTP/1.1\n")),
            "{headers}"
        );
        if let Some(expected) = expected {
            let mut data = vec![0; size];
            input.read_exact(&mut data).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&data).unwrap(), expected);
        }
        write!(stream,"HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n{reply}",reply.len()).unwrap();
        headers.to_ascii_lowercase()
    }

    #[test]
    fn normalize_mobile_and_keep_email() {
        for account in [
            "13800000000",
            "+86 138 0000 0000",
            "0086-13800000000",
            "8613800000000",
        ] {
            assert_eq!(login_account(account, "China").unwrap(), "13800000000");
        }
        for bad in ["", "+86123", "12345abc678", "+1 13800000000"] {
            assert!(login_account(bad, "China").is_err());
        }
        assert!(login_account("13800000000", "Europe").is_err());
        assert_eq!(
            login_account("user@example.test", "Europe").unwrap(),
            "user@example.test"
        );
    }

    #[test]
    fn china_sms_to_login_preserves_cookies_and_leading_zero() {
        let (mut p, listener) = local_login();
        let fake = thread::spawn(move || {
            exchange(
                &listener,
                "POST /v1/user-service/user/sendsmscode",
                Some(json!({"type":"codeLogin","phone":"13800000000"})),
                200,
                "Set-Cookie: sms_session=mock; Path=/\r\n",
                "{}",
            );
            let headers = exchange(
                &listener,
                "POST /v1/user-service/user/login",
                Some(json!({"account":"13800000000","code":"012345"})),
                200,
                "",
                r#"{"accessToken":"mock-token"}"#,
            );
            assert!(headers.contains("cookie: sms_session=mock"));
            let headers = exchange(
                &listener,
                "GET /v1/iot-service/api/user/bind",
                None,
                200,
                "",
                r#"{"devices":[]}"#,
            );
            assert!(headers.contains("authorization: bearer mock-token"));
        });
        p.client.request_code(&p.email).unwrap();
        assert_eq!(p.challenge().0["challenge"], "sms_code");
        let token = p.verify_code("012345").unwrap().unwrap();
        assert!(p.client.devices(&token).unwrap().is_empty());
        fake.join().unwrap();
    }

    #[test]
    fn sms_challenges_and_errors_do_not_count_as_sent() {
        for (status, extra, reply, reason) in [
            (403, "cf-mitigated: challenge\r\n", "private", "人机验证"),
            (418, "", r#"{"captchaId":"private"}"#, "人机验证"),
            (418, "", "private", "拒绝发送短信"),
            (403, "", "private", "拒绝发送短信"),
            (429, "", "private", "频繁"),
            (200, "", r#"{"code":9,"message":"private"}"#, "未确认"),
            (200, "", r#"{"success":false,"error":"private"}"#, "未确认"),
        ] {
            let (p, listener) = local_login();
            let fake = thread::spawn(move || {
                exchange(
                    &listener,
                    "POST /v1/user-service/user/sendsmscode",
                    None,
                    status,
                    extra,
                    reply,
                )
            });
            let error = p.client.request_code(&p.email).unwrap_err().1;
            assert!(error.contains(reason) && !error.contains("private"));
            fake.join().unwrap();
        }
    }

    #[test]
    fn phone_code_can_require_additional_tfa() {
        let (mut p, listener) = local_login();
        let fake = thread::spawn(move || {
            exchange(
                &listener,
                "POST /v1/user-service/user/login",
                Some(json!({"account":"13800000000","code":"000001"})),
                200,
                "",
                r#"{"loginType":"tfa","tfaKey":"mock"}"#,
            );
            exchange(
                &listener,
                "GET /api/csrf",
                None,
                204,
                "Set-Cookie: bbl_csrf_token=mock-csrf; Path=/\r\n",
                "",
            );
            let headers = exchange(
                &listener,
                "POST /api/sign-in/tfa",
                Some(json!({"tfaKey":"mock","tfaCode":"000002"})),
                200,
                "Set-Cookie: token=mock-token; Path=/\r\n",
                "{}",
            );
            assert!(
                headers.contains("x-bbl-csrf-token: mock-csrf")
                    && headers.contains("cookie: bbl_csrf_token=mock-csrf")
            );
        });
        assert!(p.verify_code("000001").unwrap().is_none());
        assert_eq!(p.challenge().0["challenge"], "two_factor");
        assert_eq!(
            p.verify_code("000002").unwrap().as_deref(),
            Some("mock-token")
        );
        fake.join().unwrap();
    }

    #[test]
    fn cloud_api_and_login_site_match_account_region() {
        let china = Bambu::new("China").unwrap();
        assert_eq!(china.base, "https://api.bambulab.cn");
        assert_eq!(china.site, "https://bambulab.cn");
        let global = Bambu::new("Europe").unwrap();
        assert_eq!(global.base, "https://api.bambulab.com");
        assert_eq!(global.site, "https://bambulab.com");
        assert!(Bambu::new("invalid").is_err());
    }

    #[test]
    fn inventory_must_be_explicit_and_complete() {
        for bad in [
            json!(null),
            json!([]),
            json!({}),
            json!({"devices":null}),
            json!({"devices":[{"dev_id":"test1"}, {"dev_id":""}]}),
            json!({"devices":[{"dev_id":"../test"}]}),
        ] {
            assert!(parse_devices(bad).is_err());
        }
        assert!(parse_devices(json!({"devices":[]})).unwrap().is_empty());
    }

    #[test]
    fn inventory_snapshots_cannot_establish_live_cloud_status() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        for online in [true, false] {
            let devices = parse_devices(json!({"devices":[{
                "dev_id":"TestDevice42","online":online,"print_status":"RUNNING"
            }]}))
            .unwrap();
            let changes = reconcile(&db, "first", &devices)?;
            assert_eq!(changes.start, [dns_uuid("TestDevice42")]);
            assert!(db.query_row(
                "SELECT online=0 AND mqtt_connected=0 AND firmware_control=0
                AND state='等待设备上报' AND total_layers=0 AND nozzle_temp IS NULL FROM printers",
                [],
                |r| r.get::<_, bool>(0)
            )?);
            db.execute("UPDATE printers SET online=1,mqtt_connected=1,state='running',total_layers=10,nozzle_temp=210",[])?;
        }
        Ok(())
    }

    #[test]
    fn shared_printer_moves_to_remaining_account_then_detaches() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let devices =
            parse_devices(json!({"devices":[{"dev_id":"TestDevice42","name":"TestDevice42"}]}))
                .unwrap();
        let id = dns_uuid("testdevice42");
        reconcile(&db, "first", &devices)?;
        reconcile(&db, "second", &devices)?;
        let ch = reconcile(&db, "second", &[])?;
        assert_eq!(ch.stop, [id.as_str()]);
        assert_eq!(ch.start, [id.as_str()]);
        let (account, name): (String, String) = db.query_row(
            "SELECT account_id,name FROM printers WHERE id=?",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(account, "first");
        assert!(!name.contains("TestDevice42"));
        let ch = reconcile(&db, "first", &[])?;
        assert_eq!(ch.stop, [id.as_str()]);
        assert!(ch.start.is_empty());
        assert_eq!(
            db.query_row("SELECT count(*) FROM printers", [], |r| r.get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn removing_an_account_preserves_lan_binding_and_operation() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let devices =
            parse_devices(json!({"devices":[{"dev_id":"TestDevice42","name":"Cloud"}]})).unwrap();
        let id = dns_uuid("testdevice42");
        db.execute(
            "INSERT INTO printers(id,serial,name,host,state,online,mqtt_connected,created_at,updated_at)
            VALUES(?,'TestDevice42','Mine','192.168.1.2','running',1,1,?,?)",
            params![id, now(), now()],
        )?;
        assert!(reconcile(&db, "account", &devices)?.start.is_empty());
        assert!(reconcile(&db, "account", &[])?.stop.is_empty());
        let preserved: bool = db.query_row(
            "SELECT account_id IS NULL AND source='lan' AND state='running'
            AND name='Mine' AND host='192.168.1.2' AND online AND mqtt_connected FROM printers WHERE id=?",
            [id],
            |r| r.get(0),
        )?;
        assert!(preserved);
        Ok(())
    }
}
