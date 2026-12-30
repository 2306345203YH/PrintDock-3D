use crate::{Api, ApiError, Shared, cloud, devices, library};
use anyhow::Result;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use subtle::ConstantTimeEq;

pub fn serve(listener: std::net::TcpListener, state: &Shared, remote: bool) -> Result<()> {
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let admin = devices::management()
        .merge(library::management())
        .merge(cloud::routes())
        .merge(crate::anycubic::routes());
    let mut access = crate::mobile::routes(admin, state, remote);
    if !remote {
        access = access.merge(crate::transfer::routes());
    }
    let routes=Router::new()
        .route("/",get(|| async { axum::response::Html(include_str!("../../app/static/index.html")) }))
        .route("/static/{name}",get(asset))
        .route("/android.apk",get(android))
        .route("/api/health",get(||async {Json(json!({"ok":true,"app":"printer-control","runtime":"rust","version":env!("CARGO_PKG_VERSION")}))}))
        .route("/api/dashboard",get(move |State(s):State<Shared>,headers: HeaderMap| async move {
            let paired = remote && s.mobile.authorized(&headers);
            let Json(mut dashboard) = devices::dashboard(&s,remote && !paired)?;
            dashboard["paired"] = json!(paired);
            Ok::<_,ApiError>(Json(dashboard))
        }))
        .merge(library::routes()).merge(devices::routes()).merge(access)
        .merge(crate::storage::routes())
        .merge(crate::toolpath::routes()).merge(crate::bed::routes());
    let auth = if remote {
        let config = state.remote.as_ref().expect("proxy configured");
        Some((config.address.to_string(), config.proxy.clone()))
    } else {
        None
    };
    let port = listener.local_addr()?.port();
    let app=routes.layer(DefaultBodyLimit::max(257*1024*1024))
        .layer(middleware::from_fn(move |req:Request,next:Next| {
            let allowed=permitted(req.headers(),req.method(),port,auth.as_ref());
            async move {
                if !allowed {
                    return ApiError(403,"访问来源或代理授权无效".to_string()).into_response()
                }
                let mut response=next.run(req).await;
                let h=response.headers_mut();
                h.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'"));
                h.insert(header::X_CONTENT_TYPE_OPTIONS,HeaderValue::from_static("nosniff"));
                h.insert(header::CACHE_CONTROL,HeaderValue::from_static("no-store"));
                response
            }
        })).with_state(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("本机监听失败");
    });
    Ok(())
}

fn permitted(h: &HeaderMap, method: &Method, port: u16, remote: Option<&(String, String)>) -> bool {
    let unique = |key: &'static str| {
        let mut headers = h.get_all(key).iter();
        let value = headers.next()?.to_str().ok()?;
        if headers.next().is_some() {
            None
        } else {
            Some(value)
        }
    };
    let Some(host) = unique("host") else {
        return false;
    };
    let origin = if let Some((addr, key)) = remote {
        if host != addr
            || unique("x-forwarded-proto") != Some("https")
            || !unique("x-printdock-key")
                .is_some_and(|v| bool::from(key.as_bytes().ct_eq(v.as_bytes())))
        {
            return false;
        }
        format!("https://{host}")
    } else {
        if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
            return false;
        }
        format!("http://{host}")
    };
    if h.contains_key("origin") && unique("origin") != Some(origin.as_str()) {
        return false;
    }
    if method != Method::GET && method != Method::HEAD {
        if h.contains_key("sec-fetch-site") && unique("sec-fetch-site") != Some("same-origin") {
            return false;
        }
        if remote.is_some() || h.contains_key("sec-fetch-site") {
            return unique("origin") == Some(origin.as_str());
        }
    }
    true
}

async fn android(State(s): State<Shared>) -> Api<Response> {
    let name = "PrintDock-Android-2.0.0.apk";
    let file = tokio::fs::File::open(s.home.join("dist").join(name))
        .await
        .map_err(|_| ApiError(404, "电脑上还没有生成 Android 安装包".into()))?;
    let size = file.metadata().await?.len();
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.android.package-archive".to_owned(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CONTENT_LENGTH, size.to_string()),
        ],
        axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

async fn asset(Path(name): Path<String>) -> Api<Response> {
    let (ty, data) = match name.as_str() {
        "app.js" => ("text/javascript", include_str!("../../app/static/app.js")),
        "storage.js" => (
            "text/javascript",
            include_str!("../../app/static/storage.js"),
        ),
        "storage.css" => ("text/css", include_str!("../../app/static/storage.css")),
        "bed.js" => ("text/javascript", include_str!("../../app/static/bed.js")),
        "bed.css" => ("text/css", include_str!("../../app/static/bed.css")),
        "toolpath.js" => (
            "text/javascript",
            include_str!("../../app/static/toolpath.js"),
        ),
        "three-viewer.js" => (
            "text/javascript",
            include_str!("../../app/static/three-viewer.js"),
        ),
        "three-LICENSE.txt" => (
            "text/plain",
            include_str!("../../app/static/three-LICENSE.txt"),
        ),
        "library.js" => (
            "text/javascript",
            include_str!("../../app/static/library.js"),
        ),
        "plate-pick.js" => (
            "text/javascript",
            include_str!("../../app/static/plate-pick.js"),
        ),
        "parts.js" => ("text/javascript", include_str!("../../app/static/parts.js")),
        "styles.css" => ("text/css", include_str!("../../app/static/styles.css")),
        "ui-overrides.css" => (
            "text/css",
            include_str!("../../app/static/ui-overrides.css"),
        ),
        "lucide.svg" => ("image/svg+xml", include_str!("../../app/static/lucide.svg")),
        "favicon.svg" => (
            "image/svg+xml",
            include_str!("../../app/static/favicon.svg"),
        ),
        "lucide-LICENSE.txt" => (
            "text/plain",
            include_str!("../../app/static/lucide-LICENSE.txt"),
        ),
        _ => return Err(ApiError(404, "资源不存在".into())),
    };
    Ok((
        [(header::CONTENT_TYPE, format!("{ty}; charset=utf-8"))],
        data,
    )
        .into_response())
}

#[test]
fn desktop_must_issue_an_expiring_grant_before_remote_management() -> Result<()> {
    use reqwest::blocking::Client;
    use std::{net::TcpListener, sync::Arc};
    let temp = tempfile::tempdir()?;
    let mut state = crate::AppState::init(temp.path().into(), true)?;
    let proxy = uuid::Uuid::new_v4().simple().to_string();
    Arc::get_mut(&mut state).unwrap().remote = Some(crate::Remote {
        address: "192.0.2.10".parse()?,
        ssh: "192.0.2.10".parse()?,
        proxy: proxy.clone(),
        password: String::new(),
    });
    let runtime = tokio::runtime::Runtime::new()?;
    let start = |remote| -> Result<String> {
        let socket = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", socket.local_addr()?);
        let _entered = runtime.enter();
        serve(socket, &state, remote)?;
        Ok(url)
    };
    let local = start(false)?;
    let public = start(true)?;
    let client = Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let request = |method, path: &str| {
        client
            .request(method, format!("{public}{path}"))
            .header("host", "192.0.2.10")
            .header("x-forwarded-proto", "https")
            .header("x-printdock-key", &proxy)
            .header("origin", "https://192.0.2.10")
    };
    assert_eq!(
        client.get(format!("{public}/android.apk")).send()?.status(),
        403
    );
    assert_eq!(
        request(Method::POST, "/api/mobile/code")
            .json(&())
            .send()?
            .status(),
        404
    );
    assert_eq!(
        request(Method::GET, "/api/library/recent").send()?.status(),
        403
    );
    assert_eq!(
        request(Method::POST, "/api/bambu/login")
            .json(&json!({}))
            .send()?
            .status(),
        403
    );
    assert_eq!(
        request(Method::POST, "/api/lan/discover").send()?.status(),
        403
    );
    assert_eq!(
        request(Method::POST, "/api/transfer/import")
            .json(&json!({}))
            .send()?
            .status(),
        404
    );
    let code = client
        .post(format!("{local}/api/mobile/code"))
        .json(&())
        .send()?
        .error_for_status()?
        .json::<serde_json::Value>()?;
    let redeem = || request(Method::POST, "/api/mobile/pair").json(&code).send();
    let grant = redeem()?.error_for_status()?.json::<serde_json::Value>()?;
    let token = grant["token"].as_str().unwrap();
    assert_eq!(redeem()?.status(), 403);
    let mut mobile_headers = HeaderMap::new();
    mobile_headers.insert("x-printdock-mobile", token.parse()?);
    let sid =
        cloud::phone_challenge(&state, &mobile_headers).expect("missing paired login session");
    assert_ne!(sid, token);
    assert_eq!(Some(sid), cloud::phone_challenge(&state, &mobile_headers));
    assert_eq!(
        request(Method::POST, "/api/transfer/import")
            .header("x-printdock-mobile", token)
            .json(&json!({}))
            .send()?
            .status(),
        404
    );
    let dashboard = || {
        request(Method::GET, "/api/dashboard")
            .header("x-printdock-mobile", token)
            .send()?
            .error_for_status()?
            .json::<serde_json::Value>()
    };
    assert_eq!(dashboard()?["paired"], true);
    assert_eq!(
        request(Method::GET, "/api/dashboard")
            .send()?
            .json::<serde_json::Value>()?["remote"],
        true
    );
    client
        .post(format!("{local}/api/mobile/revoke"))
        .json(&())
        .send()?
        .error_for_status()?;
    assert_eq!(dashboard()?["remote"], true);
    assert_eq!(cloud::phone_challenge(&state, &mobile_headers), None);
    assert_eq!(
        request(Method::GET, "/api/library/recent")
            .header("x-printdock-mobile", token)
            .send()?
            .status(),
        403
    );
    Ok(())
}

#[test]
fn remote_requires_authenticated_proxy_and_same_origin() {
    let auth = ("192.0.2.1".to_string(), "test".to_string());
    let mut headers = HeaderMap::new();
    headers.insert("host", "192.0.2.1".parse().unwrap());
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    assert!(!permitted(&headers, &Method::GET, 8766, Some(&auth)));
    headers.insert("x-printdock-key", "test".parse().unwrap());
    assert!(permitted(&headers, &Method::GET, 8766, Some(&auth)));
    assert!(!permitted(&headers, &Method::POST, 8766, Some(&auth)));
    headers.insert("origin", "https://192.0.2.1".parse().unwrap());
    assert!(permitted(&headers, &Method::POST, 8766, Some(&auth)));
    headers.append("origin", "https://evil.example".parse().unwrap());
    assert!(!permitted(&headers, &Method::POST, 8766, Some(&auth)));
}
