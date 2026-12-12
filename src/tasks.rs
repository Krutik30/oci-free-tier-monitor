//! Background work:
//! * a dedicated collector thread for metrics + processes (synchronous /proc reads),
//! * Tokio tasks for service discovery, OCI metadata and retention.

use std::{
    collections::VecDeque,
    panic::AssertUnwindSafe,
    time::{Duration, Instant},
};

use rusqlite::{params, Connection};

use crate::{
    alerts,
    collectors::{
        oci, processes::ProcessSampler, services,
        system::{root_fs, Snapshot, SystemCollector},
    },
    db,
    state::AppState,
    util::now_ts,
};

const SERVICES_INTERVAL: Duration = Duration::from_secs(60);
const OCI_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const OCI_RETRY: Duration = Duration::from_secs(10 * 60);
const RETENTION_INTERVAL: Duration = Duration::from_secs(3600);
/// Number of recent samples averaged for the CPU alert.
const CPU_ALERT_WINDOW: usize = 4;
/// Refresh static host facts (swap size, block devices) every N cycles.
const HOST_REFRESH_EVERY: u64 = 240;

pub fn spawn_all(app: AppState) {
    let collector_app = app.clone();
    std::thread::Builder::new()
        .name("collector".into())
        .spawn(move || collector_loop(collector_app))
        .expect("failed to start collector thread");
    tokio::spawn(services_loop(app.clone()));
    tokio::spawn(oci_loop(app.clone()));
    tokio::spawn(retention_loop(app));
}

fn collector_loop(app: AppState) {
    let mut sys = SystemCollector::new();
    let mut procs = ProcessSampler::new();
    let mut recent_cpu: VecDeque<f64> = VecDeque::with_capacity(CPU_ALERT_WINDOW);
    let boot_time = app.host().boot_time;
    // Prime counters so the first real sample has a baseline for CPU deltas.
    procs.sample(1, boot_time);
    std::thread::sleep(Duration::from_secs(2));

    let mut cycle: u64 = 0;
    loop {
        let started = Instant::now();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            collect_once(&app, &mut sys, &mut procs, &mut recent_cpu, boot_time, cycle)
        }));
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(error = %format!("{e:#}"), "metrics collection failed"),
            Err(_) => tracing::error!("metrics collection panicked; continuing"),
        }
        cycle += 1;

        // Sleep in short steps so a changed interval takes effect quickly.
        loop {
            let interval = Duration::from_secs(app.settings().collect_interval_secs);
            if started.elapsed() >= interval {
                break;
            }
            std::thread::sleep((interval - started.elapsed()).min(Duration::from_secs(1)));
        }
    }
}

fn collect_once(
    app: &AppState,
    sys: &mut SystemCollector,
    procs: &mut ProcessSampler,
    recent_cpu: &mut VecDeque<f64>,
    boot_time: u64,
    cycle: u64,
) -> anyhow::Result<()> {
    if cycle > 0 && cycle % HOST_REFRESH_EVERY == 0 {
        let fresh = sys.host_static();
        if let Ok(mut h) = app.host.write() {
            *h = fresh;
        }
    }

    let snap = sys.sample();
    let processes = procs.sample(snap.memory.total, boot_time);

    if recent_cpu.len() == CPU_ALERT_WINDOW {
        recent_cpu.pop_front();
    }
    recent_cpu.push_back(snap.cpu.usage_pct);
    let cpu_avg = recent_cpu.iter().sum::<f64>() / recent_cpu.len() as f64;

    let settings = app.settings();
    let checks = alerts::metric_checks(&settings, &snap, cpu_avg);
    let now = now_ts();
    app.db.with(|c| {
        insert_metric(c, &snap)?;
        alerts::apply(c, now, &checks, alerts::METRIC_SCOPES)
    })?;

    app.live_mut(|l| {
        l.snapshot = Some(snap);
        l.processes = processes;
    });
    Ok(())
}

pub fn insert_metric(conn: &Connection, s: &Snapshot) -> rusqlite::Result<()> {
    let (disk_total, disk_used) = root_fs(&s.filesystems).map(|f| (f.total, f.used)).unwrap_or((0, 0));
    let disk_max = s.filesystems.iter().map(|f| f.used_pct).fold(0.0_f64, f64::max);
    conn.execute(
        "INSERT OR REPLACE INTO metrics(ts, cpu_pct, load1, load5, load15, mem_total, mem_used, mem_available,
            swap_total, swap_used, disk_total, disk_used, disk_max_pct, net_rx_bps, net_tx_bps)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            s.ts,
            s.cpu.usage_pct,
            s.cpu.load1,
            s.cpu.load5,
            s.cpu.load15,
            s.memory.total as i64,
            s.memory.used as i64,
            s.memory.available as i64,
            s.memory.swap_total as i64,
            s.memory.swap_used as i64,
            disk_total as i64,
            disk_used as i64,
            disk_max,
            s.network.rx_bps,
            s.network.tx_bps,
        ],
    )?;
    Ok(())
}

async fn services_loop(app: AppState) {
    tokio::time::sleep(Duration::from_secs(1)).await;
    loop {
        let report = services::collect(&app.config.ollama_addr).await;
        let settings = app.settings();
        if report.systemd.available {
            let checks = alerts::service_checks(&settings, &report.systemd.units);
            let now = now_ts();
            if let Err(e) = app
                .db
                .call(move |c| alerts::apply(c, now, &checks, alerts::SERVICE_SCOPES))
                .await
            {
                tracing::warn!(error = %e, "service alert update failed");
            }
        }
        app.live_mut(|l| l.services = Some(report));
        tokio::time::sleep(SERVICES_INTERVAL).await;
    }
}

async fn oci_loop(app: AppState) {
    loop {
        let report = oci::detect(app.config.oci_mode).await;
        let retry = report.status == "inferred";
        if report.status == "verified" {
            tracing::info!("Oracle Cloud instance metadata verified");
        }
        app.live_mut(|l| l.oci = report);
        tokio::time::sleep(if retry { OCI_RETRY } else { OCI_INTERVAL }).await;
    }
}

async fn retention_loop(app: AppState) {
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        let days = app.settings().retention_days;
        match app.db.call(move |c| db::prune(c, now_ts(), days)).await {
            Ok(n) if n > 0 => tracing::info!(rows = n, retention_days = days, "pruned old data"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "retention job failed"),
        }
        tokio::time::sleep(RETENTION_INTERVAL).await;
    }
}
