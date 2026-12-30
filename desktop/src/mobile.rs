//! Management access is opt-in on the desktop, independent of the HTTPS site password.
use crate::{Api, ApiError, Shared};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::HeaderMap,
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Default)]
pub struct Access(Mutex<Option<Grant>>);

enum Grant {
    Pending {
        code: String,
        until: Instant,
        tries: u8,
    },
    Active {
        token: String,
        until: Instant,
    },
}

impl Access {
    fn issue(&self) -> String {
        let code = Uuid::new_v4().simple().to_string()[..12].to_owned();
        *self.0.lock().unwrap() = Some(Grant::Pending {
            code: code.clone(),
            until: Instant::now() + Duration::from_secs(180),
            tries: 5,
        });
        code
    }

    fn redeem(&self, input: &str) -> Api<String> {
        let mut guard = self.0.lock().unwrap();
        if let Some(Grant::Pending { code, until, tries }) = guard.as_mut()
            && *until > Instant::now()
            && *tries > 0
        {
            *tries -= 1;
            if bool::from(
                code.as_bytes()
                    .ct_eq(input.trim().to_ascii_lowercase().as_bytes()),
            ) {
                let token = Uuid::new_v4().simple().to_string();
                *guard = Some(Grant::Active {
                    token: token.clone(),
                    until: Instant::now() + Duration::from_secs(8 * 3600),
                });
                return Ok(token);
            }
        }
        Err(ApiError(
            403,
            "配对码无效或已过期，请在电脑上重新生成。".into(),
        ))
    }

    pub fn authorized(&self, h: &HeaderMap) -> bool {
        let mut values = h.get_all("x-printdock-mobile").iter();
        let Some(value) = values.next() else {
            return false;
        };
        values.next().is_none()
            && matches!(&*self.0.lock().unwrap(),
            Some(Grant::Active{token,until}) if *until>Instant::now() && bool::from(token.as_bytes().ct_eq(value.as_bytes())))
    }
}

#[derive(Deserialize)]
struct Pair {
    code: String,
}

async fn require_session(State(s): State<Shared>, req: Request, next: Next) -> Api<Response> {
    if !s.mobile.authorized(req.headers()) {
        return Err(ApiError(
            403,
            "请先在电脑上授权此手机管理设备和账号。".into(),
        ));
    }
    Ok(next.run(req).await)
}

async fn revoke(State(s): State<Shared>, _: Json<()>) -> Json<Value> {
    *s.mobile.0.lock().unwrap() = None;
    Json(json!({"ok":true}))
}

pub fn routes(admin: Router<Shared>, state: &Shared, remote: bool) -> Router<Shared> {
    let admin = admin.route("/api/mobile/revoke", post(revoke));
    if !remote {
        return admin.route(
            "/api/mobile/code",
            post(|State(s): State<Shared>, _: Json<()>| async move {
                Json(json!({"code":s.mobile.issue()}))
            }),
        );
    }
    admin
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ))
        .route(
            "/api/mobile/pair",
            post(
                |State(s): State<Shared>, Json(pair): Json<Pair>| async move {
                    Ok::<_, ApiError>(Json(json!({"token":s.mobile.redeem(&pair.code)?})))
                },
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_are_single_use_expiring_revocable_and_attempt_limited() {
        let access = Access::default();
        let mut h = HeaderMap::new();
        assert!(!access.authorized(&h));
        let code = access.issue();
        for _ in 0..5 {
            assert!(access.redeem("wrong").is_err());
        }
        assert!(access.redeem(&code).is_err());
        let code = access.issue();
        let key = access.redeem(&code).unwrap();
        assert!(access.redeem(&code).is_err());
        h.insert("x-printdock-mobile", key.parse().unwrap());
        assert!(access.authorized(&h));
        h.append("x-printdock-mobile", key.parse().unwrap());
        assert!(!access.authorized(&h));
        h.insert("x-printdock-mobile", key.parse().unwrap());
        access.issue();
        assert!(!access.authorized(&h));
        *access.0.lock().unwrap() = Some(Grant::Active {
            token: key,
            until: Instant::now(),
        });
        assert!(!access.authorized(&h));
    }
}
