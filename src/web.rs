//! HTTP routing, embedded dashboard assets and security headers.
//!
//! The dashboard files in `web/` are compiled into the binary with
//! `include_str!`, so a release is a single self-contained executable.

use axum::{
    extract::{DefaultBodyLimit, Request},
    http::{header, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Router,
};

use crate::{
    api, auth,
    state::{AppError, AppState},
};

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const APP_CSS: &str = include_str!("../web/app.css");
const FAVICON: &str = include_str!("../web/favicon.svg");

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub fn router(app: AppState) -> Router {
    let protected = Router::new()
        .route("/api/auth/me", get(auth::me))
        .route("/api/auth/password", post(auth::change_password))
        .route("/api/overview", get(api::overview))
        .route("/api/host", get(api::host))
        .route("/api/oci", get(api::oci))
        .route("/api/metrics/current", get(api::metrics_current))
        .route("/api/metrics/history", get(api::metrics_history))
        .route("/api/processes", get(api::processes))
        .route("/api/services", get(api::services))
        .route("/api/advisor", get(api::advisor))
        .route("/api/alerts", get(api::alerts))
        .route("/api/settings", get(api::get_settings).put(api::put_settings))
        .route("/api/tokens", get(auth::list_tokens).post(auth::create_token))
        .route("/api/tokens/:id", delete(auth::delete_token))
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::require_auth));

    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/app.css", get(app_css))
        .route("/favicon.svg", get(favicon))
        .route("/api/health", get(api::health))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .merge(protected)
        .fallback(not_found)
        .layer(middleware::from_fn(security_headers))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(app)
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-cache")],
        body,
    )
        .into_response()
}

async fn index() -> Response {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

async fn app_js() -> Response {
    asset("text/javascript; charset=utf-8", APP_JS)
}

async fn app_css() -> Response {
    asset("text/css; charset=utf-8", APP_CSS)
}

async fn favicon() -> Response {
    asset("image/svg+xml", FAVICON)
}

async fn not_found(uri: Uri) -> Response {
    if uri.path().starts_with("/api/") {
        AppError::NotFound.into_response()
    } else {
        (StatusCode::NOT_FOUND, "not found").into_response()
    }
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert("permissions-policy", HeaderValue::from_static("camera=(), microphone=(), geolocation=()"));
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::{to_bytes, Body},
        http::{Method, Request},
    };
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        collectors::system::SystemCollector, config::Config, db::Db, settings::Settings, state::App,
    };

    struct Harness {
        router: Router,
        password: String,
    }

    fn harness() -> Harness {
        let db = Db::open_in_memory().unwrap();
        let password = auth::create_admin_if_missing(&db).unwrap().unwrap();
        let dummy = auth::hash_password("dummy-password").unwrap();
        let host = SystemCollector::new().host_static();
        let app = Arc::new(App::new(Config::default(), db, Settings::default(), host, dummy));
        Harness { router: router(app), password }
    }

    fn req(method: Method, uri: &str, headers: &[(&str, &str)], body: Option<Value>) -> Request<Body> {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        match body {
            Some(json) => b
                .header("content-type", "application/json")
                .body(Body::from(json.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        }
    }

    async fn send(h: &Harness, r: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
        let res = h.router.clone().oneshot(r).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, json)
    }

    async fn login(h: &Harness) -> String {
        let body = serde_json::json!({ "username": "admin", "password": h.password });
        let (status, headers, _) = send(h, req(Method::POST, "/api/auth/login", &[], Some(body))).await;
        assert_eq!(status, StatusCode::OK);
        let cookie = headers.get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        cookie.split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn public_routes_and_headers() {
        let h = harness();
        let (status, headers, body) = send(&h, req(Method::GET, "/api/health", &[], None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["database"], true);
        assert!(headers.get(header::CONTENT_SECURITY_POLICY).is_some());

        let res = h.router.clone().oneshot(req(Method::GET, "/", &[], None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let (status, _, _) = send(&h, req(Method::GET, "/api/does-not-exist", &[], None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn protected_routes_require_auth() {
        let h = harness();
        for uri in ["/api/overview", "/api/host", "/api/processes", "/api/settings", "/api/alerts", "/api/tokens"] {
            let (status, _, _) = send(&h, req(Method::GET, uri, &[], None)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
        let (status, _, _) =
            send(&h, req(Method::GET, "/api/overview", &[("authorization", "Bearer ipt_bogus")], None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn wrong_password_is_rejected() {
        let h = harness();
        let body = serde_json::json!({ "username": "admin", "password": "wrong-password" });
        let (status, _, _) = send(&h, req(Method::POST, "/api/auth/login", &[], Some(body))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn session_csrf_and_tokens() {
        let h = harness();
        let cookie = login(&h).await;

        let (status, _, body) = send(&h, req(Method::GET, "/api/auth/me", &[("cookie", cookie.as_str())], None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auth"], "session");

        // State-changing request without the CSRF header is refused.
        let settings = serde_json::to_value(Settings::default()).unwrap();
        let (status, _, _) =
            send(&h, req(Method::PUT, "/api/settings", &[("cookie", cookie.as_str())], Some(settings.clone()))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let with_csrf = [("cookie", cookie.as_str()), ("x-infrapulse-csrf", "1")];
        let (status, _, _) = send(&h, req(Method::PUT, "/api/settings", &with_csrf, Some(settings.clone()))).await;
        assert_eq!(status, StatusCode::OK);

        // Invalid settings are rejected.
        let mut bad = settings.clone();
        bad["cpu_warn"] = serde_json::json!(99);
        bad["cpu_crit"] = serde_json::json!(50);
        let (status, _, _) = send(&h, req(Method::PUT, "/api/settings", &with_csrf, Some(bad))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Create a token, use it read-only, and confirm it cannot write.
        let (status, _, body) = send(
            &h,
            req(Method::POST, "/api/tokens", &with_csrf, Some(serde_json::json!({ "name": "ci" }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let token = body["token"].as_str().unwrap().to_string();
        let bearer = format!("Bearer {token}");

        let (status, _, _) = send(&h, req(Method::GET, "/api/alerts", &[("authorization", bearer.as_str())], None)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) =
            send(&h, req(Method::PUT, "/api/settings", &[("authorization", bearer.as_str())], Some(settings))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, _) = send(&h, req(Method::GET, "/api/tokens", &[("authorization", bearer.as_str())], None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Logout invalidates the session.
        let (status, _, _) = send(&h, req(Method::POST, "/api/auth/logout", &[("cookie", cookie.as_str())], None)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send(&h, req(Method::GET, "/api/auth/me", &[("cookie", cookie.as_str())], None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}
