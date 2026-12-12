//! Threshold alerts with a simple open/update/resolve lifecycle in SQLite.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::{
    collectors::{services::SystemdUnit, system::Snapshot},
    settings::Settings,
};

/// An open alert only resolves once the value drops this many points below
/// the warning threshold, to avoid flapping.
const HYSTERESIS: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Warning,
    Critical,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Warning => "warning",
            Level::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub key: String,
    pub level: Option<Level>,
    pub message: String,
    pub value: f64,
    pub threshold: f64,
    pub warn: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlertRow {
    pub id: i64,
    pub key: String,
    pub level: String,
    pub message: String,
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    pub started_at: i64,
    pub updated_at: i64,
    pub resolved_at: Option<i64>,
}

pub fn level_for(value: f64, warn: f64, crit: f64) -> Option<Level> {
    if value >= crit {
        Some(Level::Critical)
    } else if value >= warn {
        Some(Level::Warning)
    } else {
        None
    }
}

fn threshold_check(key: String, label: &str, value: f64, warn: f64, crit: f64) -> Check {
    let level = level_for(value, warn, crit);
    let threshold = if level == Some(Level::Critical) { crit } else { warn };
    let message = match level {
        Some(l) => format!("{label} is {value:.1}%, above the {} threshold of {threshold:.0}%", l.as_str()),
        None => format!("{label} is {value:.1}%"),
    };
    Check { key, level, message, value, threshold, warn }
}

/// Scopes the metric checks own; open alerts in these scopes that are not
/// re-reported (for example an unmounted disk) get resolved.
pub const METRIC_SCOPES: &[&str] = &["cpu", "mem", "swap", "disk:"];
pub const SERVICE_SCOPES: &[&str] = &["service:"];

pub fn metric_checks(s: &Settings, snap: &Snapshot, cpu_avg: f64) -> Vec<Check> {
    let mut v = vec![
        threshold_check("cpu".into(), "CPU usage (recent average)", cpu_avg, s.cpu_warn, s.cpu_crit),
        threshold_check("mem".into(), "Memory usage", snap.memory.used_pct, s.mem_warn, s.mem_crit),
    ];
    if snap.memory.swap_total > 0 {
        v.push(threshold_check("swap".into(), "Swap usage", snap.memory.swap_pct, s.swap_warn, s.swap_crit));
    }
    for fs in &snap.filesystems {
        v.push(threshold_check(
            format!("disk:{}", fs.mount),
            &format!("Disk usage on {}", fs.mount),
            fs.used_pct,
            s.disk_warn,
            s.disk_crit,
        ));
    }
    v
}

pub fn service_checks(s: &Settings, units: &[SystemdUnit]) -> Vec<Check> {
    if !s.alert_failed_units {
        return Vec::new();
    }
    units
        .iter()
        .filter(|u| u.active == "failed")
        .map(|u| Check {
            key: format!("service:{}", u.unit),
            level: Some(Level::Warning),
            message: format!("systemd service {} is in the failed state", u.unit),
            value: 1.0,
            threshold: 1.0,
            warn: 1.0,
        })
        .collect()
}

/// Open, update or resolve alerts to match `checks`. Open alerts whose key
/// falls in `scopes` but is absent from `checks` are resolved.
pub fn apply(conn: &mut Connection, now: i64, checks: &[Check], scopes: &[&str]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    for c in checks {
        let open: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, level FROM alerts WHERE key = ?1 AND resolved_at IS NULL",
                params![c.key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match (open, c.level) {
            (None, Some(level)) => {
                tx.execute(
                    "INSERT INTO alerts(key, level, message, value, threshold, started_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![c.key, level.as_str(), c.message, c.value, c.threshold, now],
                )?;
            }
            (Some((id, _)), Some(level)) => {
                tx.execute(
                    "UPDATE alerts SET level = ?2, message = ?3, value = ?4, threshold = ?5, updated_at = ?6
                     WHERE id = ?1",
                    params![id, level.as_str(), c.message, c.value, c.threshold, now],
                )?;
            }
            (Some((id, _)), None) => {
                if c.value < c.warn - HYSTERESIS {
                    tx.execute("UPDATE alerts SET resolved_at = ?2, updated_at = ?2 WHERE id = ?1", params![id, now])?;
                }
            }
            (None, None) => {}
        }
    }

    let reported: HashSet<&str> = checks.iter().map(|c| c.key.as_str()).collect();
    let stale: Vec<i64> = {
        let mut stmt = tx.prepare("SELECT id, key FROM alerts WHERE resolved_at IS NULL")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut ids = Vec::new();
        for row in rows {
            let (id, key) = row?;
            if scopes.iter().any(|s| key.starts_with(s)) && !reported.contains(key.as_str()) {
                ids.push(id);
            }
        }
        ids
    };
    for id in stale {
        tx.execute("UPDATE alerts SET resolved_at = ?2, updated_at = ?2 WHERE id = ?1", params![id, now])?;
    }
    tx.commit()
}

pub fn list(conn: &Connection, active_only: bool, limit: u32) -> rusqlite::Result<Vec<AlertRow>> {
    let sql = if active_only {
        "SELECT id, key, level, message, value, threshold, started_at, updated_at, resolved_at
         FROM alerts WHERE resolved_at IS NULL
         ORDER BY CASE level WHEN 'critical' THEN 0 ELSE 1 END, started_at DESC LIMIT ?1"
    } else {
        "SELECT id, key, level, message, value, threshold, started_at, updated_at, resolved_at
         FROM alerts ORDER BY started_at DESC LIMIT ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![limit], |r| {
        Ok(AlertRow {
            id: r.get(0)?,
            key: r.get(1)?,
            level: r.get(2)?,
            message: r.get(3)?,
            value: r.get(4)?,
            threshold: r.get(5)?,
            started_at: r.get(6)?,
            updated_at: r.get(7)?,
            resolved_at: r.get(8)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn check(key: &str, value: f64) -> Check {
        threshold_check(key.into(), "CPU", value, 80.0, 95.0)
    }

    #[test]
    fn levels() {
        assert_eq!(level_for(50.0, 80.0, 95.0), None);
        assert_eq!(level_for(85.0, 80.0, 95.0), Some(Level::Warning));
        assert_eq!(level_for(99.0, 80.0, 95.0), Some(Level::Critical));
    }

    #[test]
    fn lifecycle_with_hysteresis() {
        let db = Db::open_in_memory().unwrap();
        let open = |db: &Db| db.with(|c| list(c, true, 10)).unwrap();

        db.with(|c| apply(c, 1, &[check("cpu", 90.0)], METRIC_SCOPES)).unwrap();
        assert_eq!(open(&db).len(), 1);
        assert_eq!(open(&db)[0].level, "warning");

        db.with(|c| apply(c, 2, &[check("cpu", 97.0)], METRIC_SCOPES)).unwrap();
        assert_eq!(open(&db)[0].level, "critical");

        // 78 is below warn (80) but inside the hysteresis band: stays open.
        db.with(|c| apply(c, 3, &[check("cpu", 78.0)], METRIC_SCOPES)).unwrap();
        assert_eq!(open(&db).len(), 1);

        db.with(|c| apply(c, 4, &[check("cpu", 50.0)], METRIC_SCOPES)).unwrap();
        assert!(open(&db).is_empty());
        let all = db.with(|c| list(c, false, 10)).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].resolved_at, Some(4));
    }

    #[test]
    fn resolves_alerts_that_disappear() {
        let db = Db::open_in_memory().unwrap();
        let c1 = threshold_check("disk:/mnt".into(), "Disk", 95.0, 80.0, 90.0);
        db.with(|c| apply(c, 1, &[c1], METRIC_SCOPES)).unwrap();
        db.with(|c| apply(c, 2, &[check("cpu", 10.0)], METRIC_SCOPES)).unwrap();
        assert!(db.with(|c| list(c, true, 10)).unwrap().is_empty());
    }
}
