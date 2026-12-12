//! Application settings stored in SQLite as one JSON document.

use anyhow::{bail, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{config::Config, db};

const KEY: &str = "app";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub collect_interval_secs: u64,
    pub retention_days: u32,
    pub cpu_warn: f64,
    pub cpu_crit: f64,
    pub mem_warn: f64,
    pub mem_crit: f64,
    pub disk_warn: f64,
    pub disk_crit: f64,
    pub swap_warn: f64,
    pub swap_crit: f64,
    /// Raise an alert when a systemd service unit is in the failed state.
    pub alert_failed_units: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            collect_interval_secs: 15,
            retention_days: 7,
            cpu_warn: 80.0,
            cpu_crit: 95.0,
            mem_warn: 80.0,
            mem_crit: 92.0,
            disk_warn: 80.0,
            disk_crit: 90.0,
            swap_warn: 50.0,
            swap_crit: 80.0,
            alert_failed_units: true,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(5..=3600).contains(&self.collect_interval_secs) {
            bail!("collection interval must be between 5 and 3600 seconds");
        }
        if !(1..=365).contains(&self.retention_days) {
            bail!("retention must be between 1 and 365 days");
        }
        for (name, warn, crit) in [
            ("CPU", self.cpu_warn, self.cpu_crit),
            ("memory", self.mem_warn, self.mem_crit),
            ("disk", self.disk_warn, self.disk_crit),
            ("swap", self.swap_warn, self.swap_crit),
        ] {
            if !(1.0..=100.0).contains(&warn) || !(1.0..=100.0).contains(&crit) {
                bail!("{name} thresholds must be between 1 and 100");
            }
            if warn >= crit {
                bail!("{name} warning threshold must be lower than the critical threshold");
            }
        }
        Ok(())
    }

    /// Load settings, seeding them from the config file on first run.
    pub fn load_or_seed(conn: &Connection, cfg: &Config) -> rusqlite::Result<Settings> {
        if let Some(json) = db::get_setting(conn, KEY)? {
            if let Ok(s) = serde_json::from_str::<Settings>(&json) {
                if s.validate().is_ok() {
                    return Ok(s);
                }
            }
            tracing::warn!("stored settings were invalid; using defaults");
        }
        let s = Settings {
            collect_interval_secs: cfg.collect_interval_secs,
            retention_days: cfg.retention_days,
            ..Settings::default()
        };
        s.save(conn)?;
        Ok(s)
    }

    pub fn save(&self, conn: &Connection) -> rusqlite::Result<()> {
        let json = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        db::put_setting(conn, KEY, &json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        Settings::default().validate().unwrap();
    }

    #[test]
    fn rejects_inverted_thresholds() {
        let s = Settings { cpu_warn: 95.0, cpu_crit: 90.0, ..Settings::default() };
        assert!(s.validate().is_err());
    }

    #[test]
    fn seeds_from_config_then_persists() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let cfg = Config { retention_days: 3, ..Config::default() };
        let s = db.with(|c| Settings::load_or_seed(c, &cfg)).unwrap();
        assert_eq!(s.retention_days, 3);
        let changed = Settings { retention_days: 9, ..s };
        db.with(|c| changed.save(c)).unwrap();
        let again = db.with(|c| Settings::load_or_seed(c, &cfg)).unwrap();
        assert_eq!(again.retention_days, 9);
    }
}
