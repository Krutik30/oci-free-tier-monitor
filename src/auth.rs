//! Authentication: one admin user with an Argon2id password, cookie sessions
//! for the dashboard, and read-only bearer tokens for integrations.
//!
//! * Session ids and API tokens are random 256-bit values; only their SHA-256
//!   is stored, so a copy of the database does not grant access.
//! * Cookies are HttpOnly + SameSite=Strict; state-changing requests also need
//!   the `X-InfraPulse-CSRF` header, which other origins cannot send.
//! * API tokens may only make GET requests.
//! * Failed logins are rate limited per client IP.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use anyhow::anyhow;
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::{ConnectInfo, Path, Request, State},
    http::{header, HeaderMap, Method},
    middleware::Next,
    response::{IntoResponse, Response},
    Extension, Json,
};
use rand::{distributions::Alphanumeric, rngs::OsRng, Rng, RngCore};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    config::SecureCookies,
    db::Db,
    state::{ApiResult, AppError, AppState},
    util::now_ts,
};

pub const SESSION_COOKIE: &str = "infrapulse_session";
pub const CSRF_HEADER: &str = "x-infrapulse-csrf";
pub const ADMIN_USER: &str = "admin";
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);
const MIN_PASSWORD_LEN: usize = 10;
const MAX_TOKENS: i64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    Session,
    Token,
}

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub user_id: i64,
    pub username: String,
    pub kind: AuthKind,
    pub session_hash: Option<String>,
}

impl AuthContext {
    fn require_session(&self) -> ApiResult<()> {
        if self.kind == AuthKind::Session {
            Ok(())
        } else {
            Err(AppError::Forbidden("this action requires a dashboard login, not an API token".into()))
        }
    }
}

// ---------------------------------------------------------------- primitives

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow!("password hashing failed: {e}"))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
        .unwrap_or(false)
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn generate_password() -> String {
    OsRng.sample_iter(&Alphanumeric).take(20).map(char::from).collect()
}

pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

// ---------------------------------------------------------------- admin bootstrap

/// Create the admin user with a random password if no user exists yet.
/// Returns the generated password so the caller can hand it over securely.
pub fn create_admin_if_missing(db: &Db) -> anyhow::Result<Option<String>> {
    let count: i64 = db.with(|c| c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)))?;
    if count > 0 {
        return Ok(None);
    }
    let password = generate_password();
    let hash = hash_password(&password)?;
    let now = now_ts();
    db.with(|c| {
        c.execute(
            "INSERT INTO users(username, password_hash, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
            params![ADMIN_USER, hash, now],
        )
    })?;
    Ok(Some(password))
}

/// Replace the admin password with a new random one and end all sessions.
pub fn reset_admin_password(db: &Db) -> anyhow::Result<String> {
    // Make sure the row exists; its initial password is replaced right away.
    create_admin_if_missing(db)?;
    let password = generate_password();
    let hash = hash_password(&password)?;
    let now = now_ts();
    db.with(|c| {
        c.execute(
            "UPDATE users SET password_hash = ?1, updated_at = ?2 WHERE username = ?3",
            params![hash, now, ADMIN_USER],
        )?;
        c.execute("DELETE FROM sessions", [])
    })?;
    Ok(password)
}

// ---------------------------------------------------------------- request helpers

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

fn client_ip(app: &AppState, headers: &HeaderMap, peer: Option<SocketAddr>) -> IpAddr {
    if app.config.trust_proxy {
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
    }
    peer.map(|p| p.ip()).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

fn use_secure_cookie(app: &AppState, headers: &HeaderMap) -> bool {
    match app.config.secure_cookies {
        SecureCookies::Always => true,
        SecureCookies::Never => false,
        SecureCookies::Auto => headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case("https"))
            .unwrap_or(false),
    }
}

fn session_cookie(value: &str, max_age: u64, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

// ---------------------------------------------------------------- middleware

/// Require a valid session cookie or API token for every route it wraps.
pub async fn require_auth(State(app): State<AppState>, mut req: Request, next: Next) -> Response {
    let bearer = bearer_token(req.headers());
    let session = cookie_value(req.headers(), SESSION_COOKIE);
    let csrf_ok = req.headers().contains_key(CSRF_HEADER);
    let read_only = *req.method() == Method::GET || *req.method() == Method::HEAD;

    let result = match (bearer, session) {
        (Some(token), _) => token_auth(&app, token, read_only).await,
        (None, Some(sid)) => session_auth(&app, sid, read_only, csrf_ok).await,
        (None, None) => Err(AppError::Unauthorized),
    };
    match result {
        Ok(ctx) => {
            req.extensions_mut().insert(ctx);
            next.run(req).await
        }
        Err(e) => e.into_response(),
    }
}

async fn token_auth(app: &AppState, token: String, read_only: bool) -> ApiResult<AuthContext> {
    let hash = sha256_hex(&token);
    let now = now_ts();
    let row = app
        .db
        .call(move |c| {
            let row = c
                .query_row(
                    "SELECT t.id, u.id, u.username FROM api_tokens t JOIN users u ON u.id = t.user_id
                     WHERE t.token_hash = ?1",
                    params![hash],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?;
            if let Some((id, _, _)) = &row {
                c.execute(
                    "UPDATE api_tokens SET last_used_at = ?1
                     WHERE id = ?2 AND (last_used_at IS NULL OR last_used_at < ?1 - 60)",
                    params![now, *id],
                )?;
            }
            Ok(row)
        })
        .await?;
    let Some((_, user_id, username)) = row else {
        return Err(AppError::Unauthorized);
    };
    if !read_only {
        return Err(AppError::Forbidden("API tokens are read-only".into()));
    }
    Ok(AuthContext { user_id, username, kind: AuthKind::Token, session_hash: None })
}

async fn session_auth(app: &AppState, sid: String, read_only: bool, csrf_ok: bool) -> ApiResult<AuthContext> {
    let hash = sha256_hex(&sid);
    let lookup = hash.clone();
    let now = now_ts();
    let row = app
        .db
        .call(move |c| {
            c.query_row(
                "SELECT u.id, u.username FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.id_hash = ?1 AND s.expires_at > ?2",
                params![lookup, now],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        })
        .await?;
    let Some((user_id, username)) = row else {
        return Err(AppError::Unauthorized);
    };
    if !read_only && !csrf_ok {
        return Err(AppError::Forbidden("missing CSRF header".into()));
    }
    Ok(AuthContext { user_id, username, kind: AuthKind::Session, session_hash: Some(hash) })
}

// ---------------------------------------------------------------- login / logout

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

fn login_blocked(app: &AppState, ip: IpAddr) -> bool {
    let map = app.login_failures.lock().expect("limiter lock poisoned");
    map.get(&ip)
        .map(|(n, since)| *n >= MAX_FAILURES && since.elapsed() < FAILURE_WINDOW)
        .unwrap_or(false)
}

fn record_failure(app: &AppState, ip: IpAddr) {
    let mut map = app.login_failures.lock().expect("limiter lock poisoned");
    if map.len() > 10_000 {
        map.retain(|_, (_, since)| since.elapsed() < FAILURE_WINDOW);
    }
    let entry = map.entry(ip).or_insert((0, Instant::now()));
    if entry.1.elapsed() >= FAILURE_WINDOW {
        *entry = (0, Instant::now());
    }
    entry.0 += 1;
}

fn clear_failures(app: &AppState, ip: IpAddr) {
    app.login_failures.lock().expect("limiter lock poisoned").remove(&ip);
}

pub async fn login(
    State(app): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> ApiResult<Response> {
    let ip = client_ip(&app, &headers, peer.map(|p| p.0));
    if login_blocked(&app, ip) {
        tracing::warn!(%ip, "login rate limit reached");
        return Err(AppError::TooManyRequests);
    }
    if body.password.len() > 1024 || body.username.len() > 64 {
        return Err(AppError::BadRequest("input too long".into()));
    }

    let username = body.username.trim().to_string();
    let user = app
        .db
        .call(move |c| {
            c.query_row(
                "SELECT id, password_hash FROM users WHERE username = ?1",
                params![username],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        })
        .await?;
    let (user_id, hash) = match user {
        Some((id, h)) => (Some(id), h),
        None => (None, app.dummy_hash.clone()),
    };
    let password = body.password;
    let valid = tokio::task::spawn_blocking(move || verify_password(&password, &hash))
        .await
        .unwrap_or(false);

    let Some(user_id) = user_id.filter(|_| valid) else {
        record_failure(&app, ip);
        tracing::warn!(%ip, "failed login");
        return Err(AppError::Unauthorized);
    };
    clear_failures(&app, ip);

    let sid = random_hex(32);
    let sid_hash = sha256_hex(&sid);
    let now = now_ts();
    let ttl = app.config.session_ttl_hours * 3600;
    let expires = now + ttl as i64;
    app.db
        .call(move |c| {
            c.execute(
                "INSERT INTO sessions(id_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
                params![sid_hash, user_id, now, expires],
            )
        })
        .await?;
    tracing::info!(%ip, "login succeeded");

    let cookie = session_cookie(&sid, ttl, use_secure_cookie(&app, &headers));
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true, "username": ADMIN_USER }))).into_response())
}

/// Public: works with or without a valid session and always clears the cookie.
pub async fn logout(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(sid) = cookie_value(&headers, SESSION_COOKIE) {
        let hash = sha256_hex(&sid);
        app.db.call(move |c| c.execute("DELETE FROM sessions WHERE id_hash = ?1", params![hash])).await?;
    }
    let cookie = session_cookie("", 0, use_secure_cookie(&app, &headers));
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

pub async fn me(Extension(ctx): Extension<AuthContext>) -> Json<serde_json::Value> {
    Json(json!({
        "username": ctx.username,
        "auth": if ctx.kind == AuthKind::Session { "session" } else { "token" },
    }))
}

#[derive(Deserialize)]
pub struct PasswordChange {
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(app): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<PasswordChange>,
) -> ApiResult<Json<serde_json::Value>> {
    ctx.require_session()?;
    if body.new_password.chars().count() < MIN_PASSWORD_LEN || body.new_password.len() > 1024 {
        return Err(AppError::BadRequest(format!(
            "the new password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    let uid = ctx.user_id;
    let current_hash: String = app
        .db
        .call(move |c| c.query_row("SELECT password_hash FROM users WHERE id = ?1", params![uid], |r| r.get(0)))
        .await?;
    let (current, new) = (body.current_password, body.new_password);
    let new_hash = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<String>> {
        if !verify_password(&current, &current_hash) {
            return Ok(None);
        }
        hash_password(&new).map(Some)
    })
    .await
    .map_err(|e| anyhow!(e))??;
    let Some(new_hash) = new_hash else {
        return Err(AppError::BadRequest("the current password is incorrect".into()));
    };
    let keep = ctx.session_hash.clone().unwrap_or_default();
    let now = now_ts();
    app.db
        .call(move |c| {
            c.execute(
                "UPDATE users SET password_hash = ?1, updated_at = ?2 WHERE id = ?3",
                params![new_hash, now, uid],
            )?;
            // Sign out every other browser.
            c.execute("DELETE FROM sessions WHERE user_id = ?1 AND id_hash != ?2", params![uid, keep])
        })
        .await?;
    tracing::info!("admin password changed");
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- API tokens

#[derive(Serialize)]
pub struct TokenInfo {
    pub id: i64,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

pub async fn list_tokens(
    State(app): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Vec<TokenInfo>>> {
    ctx.require_session()?;
    let uid = ctx.user_id;
    let tokens = app
        .db
        .call(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, name, prefix, created_at, last_used_at FROM api_tokens
                 WHERE user_id = ?1 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map(params![uid], |r| {
                Ok(TokenInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    prefix: r.get(2)?,
                    created_at: r.get(3)?,
                    last_used_at: r.get(4)?,
                })
            })?;
            let tokens: rusqlite::Result<Vec<TokenInfo>> = rows.collect();
            tokens
        })
        .await?;
    Ok(Json(tokens))
}

#[derive(Deserialize)]
pub struct NewToken {
    pub name: String,
}

pub async fn create_token(
    State(app): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(body): Json<NewToken>,
) -> ApiResult<Json<serde_json::Value>> {
    ctx.require_session()?;
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::BadRequest("token name must be 1-64 characters".into()));
    }
    let uid = ctx.user_id;
    let count: i64 = app
        .db
        .call(move |c| c.query_row("SELECT COUNT(*) FROM api_tokens WHERE user_id = ?1", params![uid], |r| r.get(0)))
        .await?;
    if count >= MAX_TOKENS {
        return Err(AppError::BadRequest(format!("at most {MAX_TOKENS} tokens are allowed")));
    }
    let token = format!("ipt_{}", random_hex(24));
    let prefix: String = token.chars().take(10).collect();
    let hash = sha256_hex(&token);
    let now = now_ts();
    let (n, p) = (name.clone(), prefix.clone());
    let id = app
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO api_tokens(user_id, name, token_hash, prefix, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![uid, n, hash, p, now],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await?;
    tracing::info!(token_id = id, "API token created");
    // The plain token is returned exactly once and never stored.
    Ok(Json(json!({ "id": id, "name": name, "prefix": prefix, "token": token })))
}

pub async fn delete_token(
    State(app): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    ctx.require_session()?;
    let uid = ctx.user_id;
    let n = app
        .db
        .call(move |c| c.execute("DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2", params![id, uid]))
        .await?;
    if n == 0 {
        return Err(AppError::NotFound);
    }
    tracing::info!(token_id = id, "API token revoked");
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not a hash"));
    }

    #[test]
    fn random_values_are_distinct() {
        assert_eq!(random_hex(32).len(), 64);
        assert_ne!(random_hex(16), random_hex(16));
        assert_eq!(generate_password().len(), 20);
    }

    #[test]
    fn parses_cookies_and_bearer() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; infrapulse_session=abc; b=2".parse().unwrap());
        h.insert(header::AUTHORIZATION, "Bearer ipt_x".parse().unwrap());
        assert_eq!(cookie_value(&h, SESSION_COOKIE).as_deref(), Some("abc"));
        assert_eq!(bearer_token(&h).as_deref(), Some("ipt_x"));
    }

    #[test]
    fn admin_bootstrap_and_reset() {
        let db = Db::open_in_memory().unwrap();
        let pw = create_admin_if_missing(&db).unwrap().expect("password generated");
        assert!(create_admin_if_missing(&db).unwrap().is_none());
        let hash: String = db
            .with(|c| c.query_row("SELECT password_hash FROM users", [], |r| r.get(0)))
            .unwrap();
        assert!(verify_password(&pw, &hash));
        let pw2 = reset_admin_password(&db).unwrap();
        assert_ne!(pw, pw2);
    }
}
