//! Service discovery: systemd units, Docker, PostgreSQL, Nginx, Redis, Ollama,
//! listening ports and interface addresses.
//!
//! Every probe is optional and read-only. A missing tool, socket or service
//! is reported as "not installed" or "unknown"; it is never an error.

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;

use super::ports::{self, ListeningPort};
use crate::{
    httpc,
    util::{now_ts, run_cmd, which},
};

const CMD_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Default)]
pub struct ServicesReport {
    pub collected_at: i64,
    pub known: Vec<KnownService>,
    pub systemd: SystemdReport,
    pub docker: DockerReport,
    pub ollama: OllamaReport,
    pub listening: Vec<ListeningPort>,
    pub interfaces: Vec<InterfaceAddrs>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KnownService {
    pub id: String,
    pub name: String,
    pub installed: bool,
    /// running | stopped | failed | starting | not_installed | unknown
    pub state: String,
    pub unit: Option<String>,
    pub version: Option<String>,
    pub detail: Option<String>,
    pub ports: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SystemdReport {
    pub available: bool,
    pub total: usize,
    pub running: usize,
    pub failed: usize,
    pub units: Vec<SystemdUnit>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SystemdUnit {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DockerReport {
    pub installed: bool,
    pub accessible: bool,
    pub version: Option<String>,
    pub containers: Vec<Container>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct OllamaReport {
    pub installed: bool,
    pub reachable: bool,
    pub version: Option<String>,
    pub models: Vec<OllamaModel>,
    pub loaded: Vec<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OllamaModel {
    pub name: String,
    pub size_bytes: u64,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InterfaceAddrs {
    pub name: String,
    pub state: String,
    pub mac: Option<String>,
    pub addresses: Vec<IfaceAddr>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IfaceAddr {
    pub address: String,
    pub prefix: u8,
    /// loopback | private | tailscale | link_local | public | ipv6_ula | ipv6_global
    pub kind: String,
}

pub async fn collect(ollama_addr: &str) -> ServicesReport {
    let systemd = systemd_units().await;
    let listening = tokio::task::spawn_blocking(ports::listening_ports).await.unwrap_or_default();
    let docker = docker().await;
    let ollama = ollama(ollama_addr, &systemd.units).await;
    let interfaces = interfaces().await;

    let mut known = vec![
        docker_known(&docker, &systemd.units),
        postgres(&systemd.units, &listening).await,
        nginx(&systemd.units, &listening).await,
        redis(&systemd.units, &listening).await,
        ollama_known(&ollama, &systemd.units, &listening),
    ];
    known.sort_by_key(|k| !k.installed);

    ServicesReport { collected_at: now_ts(), known, systemd, docker, ollama, listening, interfaces }
}

// ---------------------------------------------------------------- systemd

async fn systemd_units() -> SystemdReport {
    let Some(systemctl) = which("systemctl") else {
        return SystemdReport { error: Some("systemctl not found".into()), ..Default::default() };
    };
    let args = ["list-units", "--type=service", "--all", "--no-pager", "--plain", "--no-legend"];
    match run_cmd(&systemctl, &args, CMD_TIMEOUT).await {
        Some(out) if out.success => {
            let units = parse_systemctl(&out.text);
            SystemdReport {
                available: true,
                total: units.len(),
                running: units.iter().filter(|u| u.sub == "running").count(),
                failed: units.iter().filter(|u| u.active == "failed").count(),
                units,
                error: None,
            }
        }
        Some(out) => SystemdReport {
            error: Some(out.text.lines().next().unwrap_or("systemctl failed").to_string()),
            ..Default::default()
        },
        None => SystemdReport { error: Some("systemctl timed out".into()), ..Default::default() },
    }
}

pub fn parse_systemctl(text: &str) -> Vec<SystemdUnit> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace().peekable();
            // Some systemd versions still print a status bullet in plain mode.
            while parts.peek().map(|p| !p.ends_with(".service")).unwrap_or(false) {
                parts.next();
            }
            let unit = parts.next()?.to_string();
            let load = parts.next()?.to_string();
            let active = parts.next()?.to_string();
            let sub = parts.next()?.to_string();
            let description = parts.collect::<Vec<_>>().join(" ");
            Some(SystemdUnit { unit, load, active, sub, description })
        })
        .collect()
}

fn find_unit<'a>(units: &'a [SystemdUnit], names: &[&str], prefix: Option<&str>) -> Option<&'a SystemdUnit> {
    // Prefer a templated instance (e.g. postgresql@16-main) that is the real service.
    prefix
        .and_then(|p| units.iter().find(|u| u.unit.starts_with(p) && u.load == "loaded"))
        .or_else(|| units.iter().find(|u| names.contains(&u.unit.as_str()) && u.load == "loaded"))
}

fn state_from_unit(u: &SystemdUnit) -> &'static str {
    match u.active.as_str() {
        "active" if u.sub == "exited" => "stopped",
        "active" | "reloading" => "running",
        "failed" => "failed",
        "activating" => "starting",
        _ => "stopped",
    }
}

fn ports_for(listening: &[ListeningPort], defaults: &[u16], procs: &[&str]) -> Vec<u16> {
    let mut v: Vec<u16> = listening
        .iter()
        .filter(|p| {
            defaults.contains(&p.port)
                || p.process.as_deref().map(|n| procs.iter().any(|x| n.starts_with(x))).unwrap_or(false)
        })
        .map(|p| p.port)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn known(
    id: &str,
    name: &str,
    installed: bool,
    unit: Option<&SystemdUnit>,
    ports: Vec<u16>,
    version: Option<String>,
    detail: Option<String>,
) -> KnownService {
    let state = match (installed, unit) {
        (false, _) => "not_installed",
        (true, Some(u)) => state_from_unit(u),
        (true, None) if !ports.is_empty() => "running",
        (true, None) => "unknown",
    };
    KnownService {
        id: id.into(),
        name: name.into(),
        installed,
        state: state.into(),
        unit: unit.map(|u| u.unit.clone()),
        version,
        detail,
        ports,
    }
}

async fn version_of(prog: &Path, args: &[&str]) -> Option<String> {
    let out = run_cmd(prog, args, CMD_TIMEOUT).await?;
    out.text.lines().next().map(|l| l.trim().to_string()).filter(|l| !l.is_empty())
}

// ---------------------------------------------------------------- PostgreSQL

async fn postgres(units: &[SystemdUnit], listening: &[ListeningPort]) -> KnownService {
    let unit = find_unit(units, &["postgresql.service"], Some("postgresql@"));
    let installed = unit.is_some() || which("postgres").is_some() || Path::new("/usr/lib/postgresql").is_dir();
    let ports = ports_for(listening, &[5432], &["postgres"]);
    let version = match which("psql") {
        Some(p) if installed => version_of(&p, &["--version"]).await,
        _ => None,
    };
    let detail = match which("pg_isready") {
        Some(p) if installed => run_cmd(&p, &["-h", "127.0.0.1", "-p", "5432", "-t", "2"], CMD_TIMEOUT)
            .await
            .map(|o| match o.code {
                Some(0) => "accepting connections on 127.0.0.1:5432".to_string(),
                Some(1) => "server is rejecting connections (starting up?)".to_string(),
                Some(2) => "no response on 127.0.0.1:5432".to_string(),
                _ => "health check could not run".to_string(),
            }),
        _ => None,
    };
    known("postgresql", "PostgreSQL", installed, unit, ports, version, detail)
}

// ---------------------------------------------------------------- Nginx

async fn nginx(units: &[SystemdUnit], listening: &[ListeningPort]) -> KnownService {
    let unit = find_unit(units, &["nginx.service"], None);
    let bin = which("nginx");
    let installed = unit.is_some() || bin.is_some();
    let ports = ports_for(listening, &[80, 443], &["nginx"]);
    let version = match bin {
        Some(p) => version_of(&p, &["-v"]).await.map(|v| v.replace("nginx version: ", "")),
        None => None,
    };
    known("nginx", "Nginx", installed, unit, ports, version, None)
}

// ---------------------------------------------------------------- Redis

async fn redis(units: &[SystemdUnit], listening: &[ListeningPort]) -> KnownService {
    let unit = find_unit(units, &["redis-server.service", "redis.service", "valkey.service"], None);
    let bin = which("redis-server");
    let installed = unit.is_some() || bin.is_some();
    let ports = ports_for(listening, &[6379], &["redis-server", "valkey"]);
    let version = match bin {
        Some(p) => version_of(&p, &["--version"]).await.and_then(|v| {
            v.split_whitespace().find_map(|w| w.strip_prefix("v=")).map(str::to_string)
        }),
        None => None,
    };
    known("redis", "Redis", installed, unit, ports, version, None)
}

// ---------------------------------------------------------------- Docker

fn docker_socket() -> Option<PathBuf> {
    ["/var/run/docker.sock", "/run/docker.sock"].into_iter().map(PathBuf::from).find(|p| p.exists())
}

async fn docker() -> DockerReport {
    let socket = docker_socket();
    let installed = which("docker").is_some() || which("dockerd").is_some() || socket.is_some();
    if !installed {
        return DockerReport::default();
    }
    let Some(socket) = socket else {
        return DockerReport {
            installed,
            note: Some("Docker is installed but its socket was not found (daemon stopped?)".into()),
            ..Default::default()
        };
    };
    docker_query(&socket).await
}

#[cfg(unix)]
async fn docker_query(socket: &Path) -> DockerReport {
    let version = match httpc::get_unix(socket, "/version", HTTP_TIMEOUT).await {
        Ok(r) if r.ok() => r.json().ok().and_then(|v| v["Version"].as_str().map(str::to_string)),
        Ok(r) => {
            return DockerReport {
                installed: true,
                note: Some(format!("Docker API returned HTTP {}", r.status)),
                ..Default::default()
            }
        }
        Err(e) => {
            let msg = e.to_string();
            let note = if msg.to_lowercase().contains("permission denied") {
                "InfraPulse cannot read the Docker socket. Access requires membership of the \
                 'docker' group, which is root-equivalent; see docs/SECURITY.md before granting it."
                    .to_string()
            } else {
                format!("Docker socket not reachable: {msg}")
            };
            return DockerReport { installed: true, note: Some(note), ..Default::default() };
        }
    };
    let containers = match httpc::get_unix(socket, "/containers/json?all=1", HTTP_TIMEOUT).await {
        Ok(r) if r.ok() => r.json().map(|v| parse_containers(&v)).unwrap_or_default(),
        _ => Vec::new(),
    };
    DockerReport { installed: true, accessible: true, version, containers, note: None }
}

#[cfg(not(unix))]
async fn docker_query(_socket: &Path) -> DockerReport {
    DockerReport { installed: true, note: Some("Docker inspection requires Linux".into()), ..Default::default() }
}

pub fn parse_containers(v: &Value) -> Vec<Container> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .map(|c| Container {
                    id: c["Id"].as_str().unwrap_or("").chars().take(12).collect(),
                    name: c["Names"][0].as_str().unwrap_or("").trim_start_matches('/').to_string(),
                    image: c["Image"].as_str().unwrap_or("").to_string(),
                    state: c["State"].as_str().unwrap_or("").to_string(),
                    status: c["Status"].as_str().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn docker_known(d: &DockerReport, units: &[SystemdUnit]) -> KnownService {
    let unit = find_unit(units, &["docker.service"], None);
    let detail = if d.accessible {
        let running = d.containers.iter().filter(|c| c.state == "running").count();
        Some(format!("{running} running / {} total containers", d.containers.len()))
    } else {
        d.note.clone()
    };
    let mut k = known("docker", "Docker", d.installed, unit, Vec::new(), d.version.clone(), detail);
    if d.installed && unit.is_none() && d.accessible {
        k.state = "running".into();
    }
    k
}

// ---------------------------------------------------------------- Ollama

async fn ollama(addr: &str, units: &[SystemdUnit]) -> OllamaReport {
    let installed = which("ollama").is_some() || find_unit(units, &["ollama.service"], None).is_some();
    let version = match httpc::get_tcp(addr, "/api/version", &[], HTTP_TIMEOUT).await {
        Ok(r) if r.ok() => r.json().ok().and_then(|v| v["version"].as_str().map(str::to_string)),
        _ => None,
    };
    let reachable = version.is_some();
    if !installed && !reachable {
        return OllamaReport::default();
    }
    if !reachable {
        return OllamaReport {
            installed,
            note: Some(format!("Ollama API not reachable at {addr}")),
            ..Default::default()
        };
    }
    let models = match httpc::get_tcp(addr, "/api/tags", &[], HTTP_TIMEOUT).await {
        Ok(r) if r.ok() => r.json().map(|v| parse_ollama_models(&v)).unwrap_or_default(),
        _ => Vec::new(),
    };
    let loaded = match httpc::get_tcp(addr, "/api/ps", &[], HTTP_TIMEOUT).await {
        Ok(r) if r.ok() => r
            .json()
            .ok()
            .and_then(|v| {
                v["models"].as_array().map(|a| {
                    a.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect::<Vec<String>>()
                })
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    OllamaReport { installed: true, reachable, version, models, loaded, note: None }
}

pub fn parse_ollama_models(v: &Value) -> Vec<OllamaModel> {
    v["models"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|m| OllamaModel {
                    name: m["name"].as_str().unwrap_or("").to_string(),
                    size_bytes: m["size"].as_u64().unwrap_or(0),
                    parameter_size: m["details"]["parameter_size"].as_str().map(str::to_string),
                    quantization: m["details"]["quantization_level"].as_str().map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn ollama_known(o: &OllamaReport, units: &[SystemdUnit], listening: &[ListeningPort]) -> KnownService {
    let unit = find_unit(units, &["ollama.service"], None);
    let ports = ports_for(listening, &[11434], &["ollama"]);
    let detail = if o.reachable {
        Some(format!("{} model(s) installed, {} loaded", o.models.len(), o.loaded.len()))
    } else {
        o.note.clone()
    };
    let mut k = known("ollama", "Ollama", o.installed, unit, ports, o.version.clone(), detail);
    if o.reachable && k.state != "running" {
        k.state = "running".into();
    }
    k
}

// ---------------------------------------------------------------- Interfaces

async fn interfaces() -> Vec<InterfaceAddrs> {
    let Some(ip) = which("ip") else { return Vec::new() };
    match run_cmd(&ip, &["-j", "addr", "show"], CMD_TIMEOUT).await {
        Some(out) if out.success => serde_json::from_str::<Value>(&out.text)
            .map(|v| parse_ip_json(&v))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub fn parse_ip_json(v: &Value) -> Vec<InterfaceAddrs> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .map(|i| InterfaceAddrs {
                    name: i["ifname"].as_str().unwrap_or("").to_string(),
                    state: i["operstate"].as_str().unwrap_or("UNKNOWN").to_string(),
                    mac: i["address"].as_str().map(str::to_string),
                    addresses: i["addr_info"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|ai| {
                                    let address = ai["local"].as_str()?.to_string();
                                    let prefix = ai["prefixlen"].as_u64().unwrap_or(0) as u8;
                                    let kind = address.parse::<IpAddr>().map(addr_kind).unwrap_or("unknown");
                                    Some(IfaceAddr { address, prefix, kind: kind.into() })
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn addr_kind(ip: IpAddr) -> &'static str {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() {
                "loopback"
            } else if o[0] == 100 && (64..128).contains(&o[1]) {
                "tailscale"
            } else if v4.is_private() {
                "private"
            } else if v4.is_link_local() {
                "link_local"
            } else {
                "public"
            }
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            if v6.is_loopback() {
                "loopback"
            } else if seg0 & 0xffc0 == 0xfe80 {
                "link_local"
            } else if seg0 == 0xfd7a {
                "tailscale"
            } else if seg0 & 0xfe00 == 0xfc00 {
                "ipv6_ula"
            } else {
                "ipv6_global"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_systemctl_plain_output() {
        let text = "nginx.service loaded active running A high performance web server\n\
                    ● pg.service loaded failed failed Broken thing\n\
                    postgresql@16-main.service loaded active running PostgreSQL Cluster 16-main\n";
        let u = parse_systemctl(text);
        assert_eq!(u.len(), 3);
        assert_eq!(u[0].unit, "nginx.service");
        assert_eq!(u[0].description, "A high performance web server");
        assert_eq!(u[1].unit, "pg.service");
        assert_eq!(u[1].active, "failed");
        let pg = find_unit(&u, &["postgresql.service"], Some("postgresql@")).unwrap();
        assert_eq!(pg.unit, "postgresql@16-main.service");
        assert_eq!(state_from_unit(pg), "running");
    }

    #[test]
    fn classifies_addresses() {
        assert_eq!(addr_kind("100.101.1.2".parse().unwrap()), "tailscale");
        assert_eq!(addr_kind("10.0.0.4".parse().unwrap()), "private");
        assert_eq!(addr_kind("127.0.0.1".parse().unwrap()), "loopback");
        assert_eq!(addr_kind("150.1.2.3".parse().unwrap()), "public");
        assert_eq!(addr_kind("fe80::1".parse().unwrap()), "link_local");
    }

    #[test]
    fn parses_docker_and_ollama_json() {
        let c = parse_containers(&serde_json::json!([
            {"Id": "0123456789abcdef", "Names": ["/web"], "Image": "nginx", "State": "running", "Status": "Up 1 hour"}
        ]));
        assert_eq!(c[0].id, "0123456789ab");
        assert_eq!(c[0].name, "web");
        let m = parse_ollama_models(&serde_json::json!({"models": [
            {"name": "llama3.2:3b", "size": 2019393189_u64, "details": {"parameter_size": "3.2B", "quantization_level": "Q4_K_M"}}
        ]}));
        assert_eq!(m[0].parameter_size.as_deref(), Some("3.2B"));
    }

    #[test]
    fn missing_service_is_not_installed() {
        let k = known("redis", "Redis", false, None, vec![], None, None);
        assert_eq!(k.state, "not_installed");
    }
}
