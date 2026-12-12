//! Shared application state and the HTTP error type.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, RwLock},
    time::Instant,
};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

use crate::{
    collectors::{
        oci::{self, OciReport},
        processes::ProcessInfo,
        services::ServicesReport,
        system::{HostStatic, Snapshot},
    },
    config::Config,
    db::Db,
    settings::Settings,
};

pub type AppState = Arc<App>;

pub struct App {
    pub config: Config,
    pub db: Db,
    pub settings: RwLock<Settings>,
    pub host: RwLock<HostStatic>,
    pub live: RwLock<Live>,
    /// Failed login attempts per client IP: (count, window start).
    pub login_failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    /// A valid Argon2 hash used to keep login timing constant for unknown users.
    pub dummy_hash: String,
    pub started_at: Instant,
}

#[derive(Default)]
pub struct Live {
    pub snapshot: Option<Snapshot>,
    pub processes: Vec<ProcessInfo>,
    pub services: Option<ServicesReport>,
    pub oci: OciReport,
}

impl App {
    pub fn new(config: Config, db: Db, settings: Settings, host: HostStatic, dummy_hash: String) -> Self {
        Self {
            config,
            db,
            settings: RwLock::new(settings),
            host: RwLock::new(host),
            live: RwLock::new(Live { oci: oci::pending(), ..Default::default() }),
            login_failures: Mutex::new(HashMap::new()),
            dummy_hash,
            started_at: Instant::now(),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn host(&self) -> HostStatic {
        self.host.read().expect("host lock poisoned").clone()
    }

    /// Run `f` with read access to live data. Never hold the guard across `.await`.
    pub fn live<T>(&self, f: impl FnOnce(&Live) -> T) -> T {
        let guard = self.live.read().expect("live lock poisoned");
        f(&guard)
    }

    pub fn live_mut(&self, f: impl FnOnce(&mut Live)) {
        let mut guard = self.live.write().expect("live lock poisoned");
        f(&mut guard)
    }
}

/// Errors returned by HTTP handlers. Internal details are logged, not sent.
#[derive(Debug)]
pub enum AppError {
    BadRequest(String),
    Unauthorized,
    Forbidden(String),
    NotFound,
    TooManyRequests,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Internal(e)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "authentication required".to_string()),
            AppError::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            AppError::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed attempts; try again later".to_string(),
            ),
            AppError::Internal(e) => {
                tracing::error!(error = %format!("{e:#}"), "request failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_string())
            }
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

pub type ApiResult<T> = Result<T, AppError>;
