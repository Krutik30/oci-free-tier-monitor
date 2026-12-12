//! JSON API handlers. Every route except `/api/health` and the login/logout
//! endpoints sits behind `auth::require_auth` (see `main.rs`).

use std::path::Path as FsPath;

use axum::{
    extract::{Query, State},
    Extension, Json,
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    advisor::{self, AdvisorInput, AdvisorReport},
    alerts::{self, AlertRow},
    auth::{AuthContext, AuthKind},
    collectors::{
        oci::OciReport,
        processes::ProcessInfo,
        services::ServicesReport,
        system::{root_fs, Snapshot},
    },
    settings::Settings,
    state::{ApiResult, AppError, AppState},
    util::now_ts,
};

/// Ports that should normally not be reachable from other machines.
const SENSITIVE_PORTS: &[(u16, &str)] = &[
    (5432, "PostgreSQL"),
    (6379, "Redis"),
    (11434, "Ollama"),
    (2375, "Docker API (unencrypted)"),
    (3306, "MySQL/MariaDB"),
    (27017, "MongoDB"),
];

// ---------------------------------------------------------------- health

/// Public liveness/readiness probe. Reveals no host details.
pub async fn health(State(app): State<AppState>) -> Json<Value> {
    let interval = app.settings().collect_interval_secs as i64;
    let last = app.live(|l| l.snapshot.as_ref().map(|s| s.ts));
    let collecting = last.map(|ts| now_ts() - ts <= interval * 3 + 5).unwrap_or(false);
    let db_ok = app.db.call(|c| c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))).await.is_ok();
    Json(json!({
        "status": if db_ok { "ok" } else { "degraded" },
        "ready": db_ok && collecting,
        "version": env!("CARGO_PKG_VERSION"),
        "database": db_ok,
        "collector": collecting,
    }))
}

// ---------------------------------------------------------------- overview

pub async fn overview(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let host = app.host();
    let settings = app.settings();
    let (snapshot, top, services, oci) = app.live(|l| {
        let mut top: Vec<ProcessInfo> = l.processes.iter().take(5).cloned().collect();
        top.sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct));
        (l.snapshot.clone(), top, l.services.clone(), l.oci.clone())
    });
    let active = app.db.call(|c| alerts::list(c, true, 50)).await?;
    let critical = active.iter().filter(|a| a.level == "critical").count();
    let warning = active.len() - critical;
    let health = if snapshot.is_none() {
        "starting"
    } else if critical > 0 {
        "critical"
    } else if warning > 0 {
        "warning"
    } else {
        "healthy"
    };

    Ok(Json(json!({
        "host": {
            "hostname": host.hostname,
            "os": host.os_pretty,
            "kernel": host.kernel,
            "arch": host.arch,
            "cpu_model": host.cpu.model,
            "logical_cores": host.cpu.logical_cores,
            "boot_time": host.boot_time,
            "virtualization": host.virtualization,
        },
        "oci": {
            "status": oci.status,
            "shape": oci.instance.as_ref().and_then(|i| i.shape.clone()),
            "region": oci.instance.as_ref().and_then(|i| i.canonical_region.clone().or_else(|| i.region.clone())),
            "availability_domain": oci.instance.as_ref().and_then(|i| i.availability_domain.clone()),
        },
        "metrics": snapshot,
        "health": { "status": health, "critical": critical, "warning": warning },
        "alerts": active,
        "services": services.as_ref().map(|s| s.known.clone()).unwrap_or_default(),
        "systemd": services.as_ref().map(|s| json!({
            "available": s.systemd.available,
            "running": s.systemd.running,
            "failed": s.systemd.failed,
            "total": s.systemd.total,
        })),
        "containers_running": services.as_ref().filter(|s| s.docker.accessible)
            .map(|s| s.docker.containers.iter().filter(|c| c.state == "running").count()),
        "top_processes": top,
        "warnings": warnings(&app, snapshot.as_ref(), services.as_ref()),
        "thresholds": settings,
    })))
}

fn warnings(app: &AppState, snap: Option<&Snapshot>, services: Option<&ServicesReport>) -> Vec<String> {
    let mut w = Vec::new();
    if !app.config.is_loopback_only() {
        w.push(format!(
            "InfraPulse is listening on {}. Make sure only trusted networks (for example Tailscale) can reach it, \
             and use HTTPS when crossing untrusted networks.",
            app.config.bind
        ));
    }
    if let Some(s) = snap {
        if s.memory.swap_total == 0 && s.memory.total < 2 * 1024 * 1024 * 1024 {
            w.push("No swap is configured on a host with less than 2 GB RAM.".to_string());
        }
    }
    if let Some(sv) = services {
        for p in sv.listening.iter().filter(|p| p.exposure == "all_interfaces") {
            if let Some((_, name)) = SENSITIVE_PORTS.iter().find(|(port, _)| *port == p.port) {
                w.push(format!(
                    "{name} port {} is listening on all interfaces. Bind it to localhost or a private address \
                     unless remote access is intended.",
                    p.port
                ));
            }
        }
        if sv.systemd.failed > 0 {
            w.push(format!("{} systemd service(s) are in the failed state.", sv.systemd.failed));
        }
    }
    w.dedup();
    w
}

// ---------------------------------------------------------------- host / oci / metrics

pub async fn host(State(app): State<AppState>) -> Json<Value> {
    let host = app.host();
    let (snapshot, interfaces) = app.live(|l| {
        (l.snapshot.clone(), l.services.as_ref().map(|s| s.interfaces.clone()).unwrap_or_default())
    });
    Json(json!({
        "host": host,
        "uptime_secs": snapshot.as_ref().map(|s| s.uptime_secs),
        "filesystems": snapshot.as_ref().map(|s| s.filesystems.clone()).unwrap_or_default(),
        "network": snapshot.as_ref().map(|s| s.network.clone()),
        "interfaces": interfaces,
        "memory": snapshot.as_ref().map(|s| s.memory.clone()),
        "cpu": snapshot.as_ref().map(|s| s.cpu.clone()),
    }))
}

pub async fn oci(State(app): State<AppState>) -> Json<OciReport> {
    Json(app.live(|l| l.oci.clone()))
}

pub async fn metrics_current(State(app): State<AppState>) -> ApiResult<Json<Snapshot>> {
    app.live(|l| l.snapshot.clone())
        .map(Json)
        .ok_or_else(|| AppError::BadRequest("metrics are not collected yet; try again in a few seconds".into()))
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    pub range: Option<String>,
}

#[derive(Serialize)]
pub struct HistoryPoint {
    pub t: i64,
    pub cpu: f64,
    pub cpu_max: f64,
    pub mem_pct: f64,
    pub swap_pct: f64,
    pub disk_pct: f64,
    pub disk_max_pct: f64,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub load1: f64,
}

pub fn range_secs(range: &str) -> Option<i64> {
    Some(match range {
        "1h" => 3600,
        "6h" => 6 * 3600,
        "24h" => 24 * 3600,
        "7d" => 7 * 86_400,
        "30d" => 30 * 86_400,
        _ => return None,
    })
}

/// Read a nullable aggregate column, rounded to one decimal.
fn col_f64(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<f64> {
    Ok((r.get::<_, Option<f64>>(i)?.unwrap_or(0.0) * 10.0).round() / 10.0)
}

pub async fn metrics_history(
    State(app): State<AppState>,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<Json<Value>> {
    let range = q.range.unwrap_or_else(|| "1h".to_string());
    let secs = range_secs(&range).ok_or_else(|| AppError::BadRequest("range must be 1h, 6h, 24h, 7d or 30d".into()))?;
    // About 240 points per chart regardless of range.
    let bucket = (secs / 240).max(app.settings().collect_interval_secs as i64).max(1);
    let since = now_ts() - secs;
    let points = app
        .db
        .call(move |c| {
            let mut stmt = c.prepare(
                "SELECT (ts / ?1) * ?1 AS b,
                        AVG(cpu_pct), MAX(cpu_pct),
                        AVG(CASE WHEN mem_total > 0 THEN mem_used * 100.0 / mem_total END),
                        AVG(CASE WHEN swap_total > 0 THEN swap_used * 100.0 / swap_total ELSE 0 END),
                        AVG(CASE WHEN disk_total > 0 THEN disk_used * 100.0 / disk_total END),
                        MAX(disk_max_pct),
                        AVG(net_rx_bps), AVG(net_tx_bps), AVG(load1)
                 FROM metrics WHERE ts >= ?2 GROUP BY b ORDER BY b",
            )?;
            let f = col_f64;
            let rows = stmt.query_map(params![bucket, since], |r| {
                Ok(HistoryPoint {
                    t: r.get(0)?,
                    cpu: f(r, 1)?,
                    cpu_max: f(r, 2)?,
                    mem_pct: f(r, 3)?,
                    swap_pct: f(r, 4)?,
                    disk_pct: f(r, 5)?,
                    disk_max_pct: f(r, 6)?,
                    rx_bps: f(r, 7)?,
                    tx_bps: f(r, 8)?,
                    load1: f(r, 9)?,
                })
            })?;
            let points: rusqlite::Result<Vec<HistoryPoint>> = rows.collect();
            points
        })
        .await?;
    Ok(Json(json!({ "range": range, "bucket_secs": bucket, "points": points })))
}

// ---------------------------------------------------------------- processes / services

#[derive(Deserialize)]
pub struct ProcessQuery {
    pub sort: Option<String>,
    pub order: Option<String>,
    pub q: Option<String>,
    pub limit: Option<usize>,
}

pub async fn processes(State(app): State<AppState>, Query(q): Query<ProcessQuery>) -> ApiResult<Json<Value>> {
    let (mut list, sampled_at) = app.live(|l| (l.processes.clone(), l.snapshot.as_ref().map(|s| s.ts)));
    let total = list.len();
    if let Some(filter) = q.q.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        let f = filter.to_lowercase();
        list.retain(|p| p.name.to_lowercase().contains(&f) || p.user.to_lowercase().contains(&f) || p.pid.to_string() == f);
    }
    let desc = q.order.as_deref() != Some("asc");
    match q.sort.as_deref().unwrap_or("cpu") {
        "cpu" => list.sort_by(|a, b| a.cpu_pct.total_cmp(&b.cpu_pct)),
        "mem" => list.sort_by_key(|p| p.mem_bytes),
        "pid" => list.sort_by_key(|p| p.pid),
        "name" => list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        "user" => list.sort_by(|a, b| a.user.cmp(&b.user)),
        "threads" => list.sort_by_key(|p| p.threads),
        other => return Err(AppError::BadRequest(format!("unknown sort field {other:?}"))),
    }
    if desc {
        list.reverse();
    }
    let matched = list.len();
    list.truncate(q.limit.unwrap_or(200).clamp(1, 2000));
    Ok(Json(json!({
        "total": total,
        "matched": matched,
        "sampled_at": sampled_at,
        "processes": list,
    })))
}

pub async fn services(State(app): State<AppState>) -> ApiResult<Json<ServicesReport>> {
    app.live(|l| l.services.clone())
        .map(Json)
        .ok_or_else(|| AppError::BadRequest("service discovery has not finished yet; try again shortly".into()))
}

// ---------------------------------------------------------------- advisor

pub async fn advisor(State(app): State<AppState>) -> ApiResult<Json<AdvisorReport>> {
    let host = app.host();
    let (snapshot, services, oci) = app.live(|l| (l.snapshot.clone(), l.services.clone(), l.oci.clone()));
    let snap = snapshot
        .ok_or_else(|| AppError::BadRequest("metrics are not collected yet; try again in a few seconds".into()))?;
    let since = now_ts() - 3600;
    let (avg, peak, min_avail, samples) = app
        .db
        .call(move |c| {
            c.query_row(
                "SELECT AVG(cpu_pct), MAX(cpu_pct), MIN(mem_available), COUNT(*) FROM metrics WHERE ts >= ?1",
                params![since],
                |r| {
                    Ok((
                        r.get::<_, Option<f64>>(0)?,
                        r.get::<_, Option<f64>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
        })
        .await?;
    let root = root_fs(&snap.filesystems);
    let input = AdvisorInput {
        arch: host.arch.clone(),
        logical_cores: host.cpu.logical_cores.max(snap.cpu.logical_cores),
        cpu_avg_pct: avg.unwrap_or(snap.cpu.usage_pct),
        cpu_peak_pct: peak.unwrap_or(snap.cpu.usage_pct),
        mem_total: snap.memory.total,
        mem_available: snap.memory.available,
        mem_available_min: min_avail.map(|v| v.max(0) as u64).unwrap_or(snap.memory.available),
        swap_total: snap.memory.swap_total,
        swap_used: snap.memory.swap_used,
        disk_total: root.map(|f| f.total).unwrap_or(0),
        disk_available: root.map(|f| f.available).unwrap_or(0),
        // /proc paths stay visible under systemd's PrivateDevices=yes; /dev ones may not.
        gpu: ["/proc/driver/nvidia/version", "/dev/nvidia0", "/dev/kfd"].iter().any(|p| FsPath::new(p).exists()),
        installed: services
            .as_ref()
            .map(|s| s.known.iter().filter(|k| k.installed).map(|k| k.id.clone()).collect())
            .unwrap_or_default(),
        oci_shape: oci.instance.as_ref().and_then(|i| i.shape.clone()),
        oci_ocpus: oci.instance.as_ref().and_then(|i| i.ocpus),
        history_samples: samples.max(0) as u32,
    };
    Ok(Json(advisor::advise(&input)))
}

// ---------------------------------------------------------------- alerts

#[derive(Deserialize)]
pub struct AlertQuery {
    pub active: Option<bool>,
    pub limit: Option<u32>,
}

pub async fn alerts(State(app): State<AppState>, Query(q): Query<AlertQuery>) -> ApiResult<Json<Vec<AlertRow>>> {
    let active = q.active.unwrap_or(false);
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    Ok(Json(app.db.call(move |c| alerts::list(c, active, limit)).await?))
}

// ---------------------------------------------------------------- settings

pub async fn get_settings(State(app): State<AppState>, Extension(ctx): Extension<AuthContext>) -> Json<Value> {
    let cfg = &app.config;
    Json(json!({
        "settings": app.settings(),
        "runtime": {
            "bind": cfg.bind.to_string(),
            "loopback_only": cfg.is_loopback_only(),
            "data_dir": cfg.data_dir.display().to_string(),
            "config_file": cfg.source.as_ref().map(|p| p.display().to_string()),
            "session_ttl_hours": cfg.session_ttl_hours,
            "trust_proxy": cfg.trust_proxy,
            "version": env!("CARGO_PKG_VERSION"),
        },
        "auth": if ctx.kind == AuthKind::Session { "session" } else { "token" },
    }))
}

pub async fn put_settings(
    State(app): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(new): Json<Settings>,
) -> ApiResult<Json<Settings>> {
    if ctx.kind != AuthKind::Session {
        return Err(AppError::Forbidden("settings can only be changed from the dashboard".into()));
    }
    new.validate().map_err(|e| AppError::BadRequest(e.to_string()))?;
    let to_save = new.clone();
    app.db.call(move |c| to_save.save(c)).await?;
    if let Ok(mut s) = app.settings.write() {
        *s = new.clone();
    }
    tracing::info!("settings updated");
    Ok(Json(new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(range_secs("1h"), Some(3600));
        assert_eq!(range_secs("30d"), Some(30 * 86_400));
        assert_eq!(range_secs("1y"), None);
    }
}
