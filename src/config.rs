//! Runtime configuration.
//!
//! Values are read from environment variables first, then from an optional
//! `KEY=VALUE` file (default `/etc/infrapulse/infrapulse.env`), then defaults.
//! Collection interval, retention and thresholds are only *initial* values:
//! once the database exists, the Settings page (stored in SQLite) is the
//! source of truth for them.

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/infrapulse/infrapulse.env";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecureCookies {
    /// Mark cookies `Secure` when the request arrived through an HTTPS proxy
    /// (`X-Forwarded-Proto: https`).
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OciMode {
    /// Query the metadata service only when DMI data says this is Oracle Cloud.
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    pub collect_interval_secs: u64,
    pub retention_days: u32,
    pub oci_mode: OciMode,
    pub secure_cookies: SecureCookies,
    pub session_ttl_hours: u64,
    /// Trust `X-Forwarded-For` / `X-Forwarded-Proto` from a local reverse proxy.
    pub trust_proxy: bool,
    pub ollama_addr: String,
    /// Where the config file was read from, if any (for display only).
    pub source: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8080".parse().expect("valid default bind"),
            data_dir: PathBuf::from("./data"),
            collect_interval_secs: 15,
            retention_days: 7,
            oci_mode: OciMode::Auto,
            secure_cookies: SecureCookies::Auto,
            session_ttl_hours: 12,
            trust_proxy: false,
            ollama_addr: "127.0.0.1:11434".to_string(),
            source: None,
        }
    }
}

impl Config {
    /// Load configuration. An explicitly given file must exist; the default
    /// file is used only when present and readable.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let (file, source) = match explicit {
            Some(p) => {
                let text = std::fs::read_to_string(p)
                    .with_context(|| format!("cannot read config file {}", p.display()))?;
                (parse_env_file(&text), Some(p.to_path_buf()))
            }
            None => match std::fs::read_to_string(DEFAULT_CONFIG_PATH) {
                Ok(text) => (parse_env_file(&text), Some(PathBuf::from(DEFAULT_CONFIG_PATH))),
                Err(_) => (HashMap::new(), None),
            },
        };
        let env: HashMap<String, String> = std::env::vars()
            .filter(|(k, _)| k.starts_with("INFRAPULSE_"))
            .collect();
        let mut cfg = Self::from_maps(&env, &file)?;
        cfg.source = source;
        Ok(cfg)
    }

    /// Build a config from environment values (highest priority) and file values.
    pub fn from_maps(env: &HashMap<String, String>, file: &HashMap<String, String>) -> Result<Self> {
        let get = |key: &str| -> Option<String> {
            env.get(key)
                .or_else(|| file.get(key))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let mut cfg = Config::default();

        if let Some(v) = get("INFRAPULSE_BIND") {
            cfg.bind = v
                .parse()
                .with_context(|| format!("INFRAPULSE_BIND must be IP:PORT, got {v:?}"))?;
        }
        if let Some(v) = get("INFRAPULSE_DATA_DIR") {
            cfg.data_dir = PathBuf::from(v);
        }
        if let Some(v) = get("INFRAPULSE_COLLECT_INTERVAL_SECS") {
            let n: u64 = v.parse().context("INFRAPULSE_COLLECT_INTERVAL_SECS must be a number")?;
            cfg.collect_interval_secs = n.clamp(5, 3600);
        }
        if let Some(v) = get("INFRAPULSE_RETENTION_DAYS") {
            let n: u32 = v.parse().context("INFRAPULSE_RETENTION_DAYS must be a number")?;
            cfg.retention_days = n.clamp(1, 365);
        }
        if let Some(v) = get("INFRAPULSE_OCI_METADATA") {
            cfg.oci_mode = match v.to_ascii_lowercase().as_str() {
                "auto" => OciMode::Auto,
                "on" | "true" | "1" => OciMode::On,
                "off" | "false" | "0" => OciMode::Off,
                other => bail!("INFRAPULSE_OCI_METADATA must be auto, on or off, got {other:?}"),
            };
        }
        if let Some(v) = get("INFRAPULSE_SECURE_COOKIES") {
            cfg.secure_cookies = match v.to_ascii_lowercase().as_str() {
                "auto" => SecureCookies::Auto,
                "true" | "on" | "1" | "always" => SecureCookies::Always,
                "false" | "off" | "0" | "never" => SecureCookies::Never,
                other => bail!("INFRAPULSE_SECURE_COOKIES must be auto, true or false, got {other:?}"),
            };
        }
        if let Some(v) = get("INFRAPULSE_SESSION_TTL_HOURS") {
            let n: u64 = v.parse().context("INFRAPULSE_SESSION_TTL_HOURS must be a number")?;
            cfg.session_ttl_hours = n.clamp(1, 24 * 30);
        }
        if let Some(v) = get("INFRAPULSE_TRUST_PROXY") {
            cfg.trust_proxy = parse_bool(&v)
                .with_context(|| format!("INFRAPULSE_TRUST_PROXY must be true or false, got {v:?}"))?;
        }
        if let Some(v) = get("INFRAPULSE_OLLAMA_ADDR") {
            cfg.ollama_addr = v;
        }
        Ok(cfg)
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("infrapulse.db")
    }

    pub fn is_loopback_only(&self) -> bool {
        self.bind.ip().is_loopback()
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "on" | "1" | "yes" => Some(true),
        "false" | "off" | "0" | "no" => Some(false),
        _ => None,
    }
}

/// Parse a systemd-style environment file: `KEY=VALUE`, `#` comments,
/// optional `export ` prefix and optional surrounding quotes.
pub fn parse_env_file(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            let mut v = v.trim();
            if v.len() >= 2
                && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
            {
                v = &v[1..v.len() - 1];
            }
            map.insert(k.trim().to_string(), v.to_string());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_file() {
        let m = parse_env_file("# c\nexport A=1\nB = \"two words\"\n\nC='x'\nbad line\n");
        assert_eq!(m.get("A").unwrap(), "1");
        assert_eq!(m.get("B").unwrap(), "two words");
        assert_eq!(m.get("C").unwrap(), "x");
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn env_overrides_file_and_defaults_are_secure() {
        let cfg = Config::from_maps(&HashMap::new(), &HashMap::new()).unwrap();
        assert!(cfg.is_loopback_only());

        let mut file = HashMap::new();
        file.insert("INFRAPULSE_BIND".to_string(), "0.0.0.0:9000".to_string());
        file.insert("INFRAPULSE_COLLECT_INTERVAL_SECS".to_string(), "1".to_string());
        let mut env = HashMap::new();
        env.insert("INFRAPULSE_BIND".to_string(), "127.0.0.1:9100".to_string());
        let cfg = Config::from_maps(&env, &file).unwrap();
        assert_eq!(cfg.bind.port(), 9100);
        assert_eq!(cfg.collect_interval_secs, 5, "interval is clamped");
    }

    #[test]
    fn rejects_bad_values() {
        let mut env = HashMap::new();
        env.insert("INFRAPULSE_BIND".to_string(), "localhost".to_string());
        assert!(Config::from_maps(&env, &HashMap::new()).is_err());
    }
}
