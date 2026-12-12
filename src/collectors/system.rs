//! Host identity, CPU, memory, filesystems and network counters.
//!
//! Uses `sysinfo` for CPU, memory, OS identity and filesystems, and reads
//! `/proc` and `/sys` directly for network counters and block devices.

use std::{collections::HashMap, time::Instant};

use serde::Serialize;
use sysinfo::{Disks, System};

use crate::util::{now_ts, pct, read_trim, round1};

#[derive(Debug, Clone, Serialize)]
pub struct HostStatic {
    pub hostname: String,
    pub os_name: String,
    pub os_version: String,
    pub os_pretty: String,
    pub kernel: String,
    pub arch: String,
    pub boot_time: u64,
    pub cpu: CpuInfo,
    pub memory_total: u64,
    pub swap_total: u64,
    pub virtualization: Option<String>,
    pub block_devices: Vec<BlockDevice>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuInfo {
    pub model: String,
    pub vendor: String,
    pub arch: String,
    pub logical_cores: usize,
    pub frequency_mhz: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockDevice {
    pub name: String,
    pub size_bytes: u64,
    pub rotational: Option<bool>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub ts: i64,
    pub uptime_secs: u64,
    pub cpu: CpuStats,
    pub memory: MemoryStats,
    pub filesystems: Vec<Filesystem>,
    pub network: NetworkStats,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuStats {
    pub usage_pct: f64,
    pub per_core_pct: Vec<f64>,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub logical_cores: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryStats {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub used_pct: f64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub swap_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Filesystem {
    pub device: String,
    pub mount: String,
    pub fs_type: String,
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub used_pct: f64,
    pub removable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkStats {
    /// Sum over physical-looking interfaces (excludes lo, veth*, docker*, br-*).
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub interfaces: Vec<InterfaceStats>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InterfaceStats {
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

/// Raw counters for one interface from /proc/net/dev.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetCounters {
    pub rx_bytes: u64,
    pub rx_errors: u64,
    pub tx_bytes: u64,
    pub tx_errors: u64,
}

pub struct SystemCollector {
    sys: System,
    prev_net: HashMap<String, NetCounters>,
    prev_net_at: Option<Instant>,
}

impl SystemCollector {
    pub fn new() -> Self {
        let mut sys = System::new();
        sys.refresh_cpu_all();
        sys.refresh_memory();
        Self { sys, prev_net: HashMap::new(), prev_net_at: None }
    }

    pub fn host_static(&self) -> HostStatic {
        let cpus = self.sys.cpus();
        let first = cpus.first();
        let mut model = first.map(|c| c.brand().trim().to_string()).unwrap_or_default();
        let mut vendor = first.map(|c| c.vendor_id().trim().to_string()).unwrap_or_default();
        if model.is_empty() || vendor.is_empty() {
            let (m, v) = cpuinfo_fallback();
            if model.is_empty() {
                model = m.unwrap_or_else(|| "Unknown".to_string());
            }
            if vendor.is_empty() {
                vendor = v.unwrap_or_else(|| "Unknown".to_string());
            }
        }
        HostStatic {
            hostname: System::host_name().unwrap_or_else(|| "unknown".to_string()),
            os_name: System::name().unwrap_or_else(|| "Linux".to_string()),
            os_version: System::os_version().unwrap_or_default(),
            os_pretty: System::long_os_version().unwrap_or_else(|| "Linux".to_string()),
            kernel: System::kernel_version().unwrap_or_default(),
            arch: std::env::consts::ARCH.to_string(),
            boot_time: System::boot_time(),
            cpu: CpuInfo {
                model,
                vendor,
                arch: std::env::consts::ARCH.to_string(),
                logical_cores: cpus.len(),
                frequency_mhz: first.map(|c| c.frequency()).unwrap_or(0),
            },
            memory_total: self.sys.total_memory(),
            swap_total: self.sys.total_swap(),
            virtualization: detect_virtualization(),
            block_devices: block_devices(),
        }
    }

    /// Take one sample. CPU usage is averaged since the previous call.
    pub fn sample(&mut self) -> Snapshot {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();

        let per_core: Vec<f64> = self.sys.cpus().iter().map(|c| round1(c.cpu_usage() as f64)).collect();
        let load = System::load_average();
        let total = self.sys.total_memory();
        let available = self.sys.available_memory().min(total);
        let used = total.saturating_sub(available);
        let swap_total = self.sys.total_swap();
        let swap_used = self.sys.used_swap().min(swap_total);

        Snapshot {
            ts: now_ts(),
            uptime_secs: System::uptime(),
            cpu: CpuStats {
                usage_pct: round1(self.sys.global_cpu_usage() as f64),
                logical_cores: per_core.len(),
                per_core_pct: per_core,
                load1: load.one,
                load5: load.five,
                load15: load.fifteen,
            },
            memory: MemoryStats {
                total,
                used,
                available,
                used_pct: round1(pct(used, total)),
                swap_total,
                swap_used,
                swap_pct: round1(pct(swap_used, swap_total)),
            },
            filesystems: filesystems(),
            network: self.network(),
        }
    }

    fn network(&mut self) -> NetworkStats {
        let now = Instant::now();
        let current = std::fs::read_to_string("/proc/net/dev")
            .map(|t| parse_net_dev(&t))
            .unwrap_or_default();
        let elapsed = self.prev_net_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);

        let mut interfaces = Vec::new();
        let (mut rx_sum, mut tx_sum) = (0.0, 0.0);
        for (name, c) in &current {
            let (rx_bps, tx_bps) = match (self.prev_net.get(name), elapsed > 0.0) {
                (Some(p), true) => (
                    c.rx_bytes.saturating_sub(p.rx_bytes) as f64 / elapsed,
                    c.tx_bytes.saturating_sub(p.tx_bytes) as f64 / elapsed,
                ),
                _ => (0.0, 0.0),
            };
            if counts_toward_total(name) {
                rx_sum += rx_bps;
                tx_sum += tx_bps;
            }
            interfaces.push(InterfaceStats {
                name: name.clone(),
                rx_bytes: c.rx_bytes,
                tx_bytes: c.tx_bytes,
                rx_bps: rx_bps.round(),
                tx_bps: tx_bps.round(),
                rx_errors: c.rx_errors,
                tx_errors: c.tx_errors,
            });
        }
        interfaces.sort_by(|a, b| a.name.cmp(&b.name));
        self.prev_net = current.into_iter().collect();
        self.prev_net_at = Some(now);
        NetworkStats { rx_bps: rx_sum.round(), tx_bps: tx_sum.round(), interfaces }
    }
}

impl Default for SystemCollector {
    fn default() -> Self {
        Self::new()
    }
}

/// Interfaces that represent real traffic in and out of the host.
fn counts_toward_total(name: &str) -> bool {
    !(name == "lo"
        || name.starts_with("veth")
        || name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("virbr"))
}

/// Parse /proc/net/dev into (interface, counters).
pub fn parse_net_dev(text: &str) -> Vec<(String, NetCounters)> {
    text.lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if f.len() < 16 {
                return None;
            }
            Some((
                name.trim().to_string(),
                NetCounters { rx_bytes: f[0], rx_errors: f[2], tx_bytes: f[8], tx_errors: f[10] },
            ))
        })
        .collect()
}

const IGNORED_FS: &[&str] = &[
    "tmpfs", "devtmpfs", "squashfs", "overlay", "efivarfs", "ramfs", "autofs", "proc", "sysfs",
    "cgroup", "cgroup2", "nsfs", "fuse.lxcfs", "fuse.snapfuse", "tracefs", "debugfs",
];

/// Real, mounted filesystems (deduplicated by mount point).
pub fn filesystems() -> Vec<Filesystem> {
    let disks = Disks::new_with_refreshed_list();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for d in disks.list() {
        let fs_type = d.file_system().to_string_lossy().to_string();
        let mount = d.mount_point().to_string_lossy().to_string();
        let total = d.total_space();
        if total == 0
            || IGNORED_FS.contains(&fs_type.as_str())
            || mount.starts_with("/snap/")
            || mount.starts_with("/run/")
            || mount.starts_with("/var/lib/docker/")
            || !seen.insert(mount.clone())
        {
            continue;
        }
        let available = d.available_space().min(total);
        let used = total - available;
        out.push(Filesystem {
            device: d.name().to_string_lossy().to_string(),
            mount,
            fs_type,
            total,
            used,
            available,
            used_pct: round1(pct(used, total)),
            removable: d.is_removable(),
        });
    }
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

/// The root filesystem, or the largest one if "/" is not listed.
pub fn root_fs(fs: &[Filesystem]) -> Option<&Filesystem> {
    fs.iter().find(|f| f.mount == "/").or_else(|| fs.iter().max_by_key(|f| f.total))
}

fn block_devices() -> Vec<BlockDevice> {
    let Ok(entries) = std::fs::read_dir("/sys/block") else {
        return Vec::new();
    };
    let mut out: Vec<BlockDevice> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if ["loop", "ram", "zram", "dm-", "sr"].iter().any(|p| name.starts_with(p)) {
                return None;
            }
            let base = e.path();
            let sectors: u64 = read_trim(base.join("size"))?.parse().ok()?;
            if sectors == 0 {
                return None;
            }
            Some(BlockDevice {
                name,
                size_bytes: sectors * 512,
                rotational: read_trim(base.join("queue/rotational")).map(|v| v == "1"),
                model: read_trim(base.join("device/model")),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn detect_virtualization() -> Option<String> {
    let vendor = read_trim("/sys/class/dmi/id/sys_vendor");
    let product = read_trim("/sys/class/dmi/id/product_name");
    match (vendor, product) {
        (Some(v), Some(p)) => Some(format!("{v} {p}")),
        (Some(v), None) => Some(v),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

/// Model and vendor from /proc/cpuinfo, mapping common ARM part numbers.
fn cpuinfo_fallback() -> (Option<String>, Option<String>) {
    let Ok(text) = std::fs::read_to_string("/proc/cpuinfo") else {
        return (None, None);
    };
    parse_cpuinfo(&text)
}

pub fn parse_cpuinfo(text: &str) -> (Option<String>, Option<String>) {
    let field = |key: &str| {
        text.lines()
            .find(|l| l.split(':').next().map(|k| k.trim() == key).unwrap_or(false))
            .and_then(|l| l.split_once(':'))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let model = field("model name").or_else(|| {
        field("CPU part").map(|part| {
            match part.as_str() {
                "0xd0c" => "ARM Neoverse-N1",
                "0xd40" => "ARM Neoverse-V1",
                "0xd49" => "ARM Neoverse-N2",
                "0xd4f" => "ARM Neoverse-V2",
                "0xac3" => "Ampere-1",
                "0xac4" => "Ampere-1a",
                _ => "ARM CPU",
            }
            .to_string()
        })
    });
    let vendor = field("vendor_id").or_else(|| {
        field("CPU implementer").map(|imp| {
            match imp.as_str() {
                "0x41" => "ARM",
                "0xc0" => "Ampere",
                "0x51" => "Qualcomm",
                _ => "ARM-compatible",
            }
            .to_string()
        })
    });
    (model, vendor)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET_DEV: &str = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000      10    0    0    0     0          0         0     1000      10    0    0    0     0       0          0
  ens3: 5000      50    1    0    0     0          0         0     7000      70    2    0    0     0       0          0
";

    #[test]
    fn parses_proc_net_dev() {
        let v = parse_net_dev(NET_DEV);
        assert_eq!(v.len(), 2);
        let ens3 = &v.iter().find(|(n, _)| n == "ens3").unwrap().1;
        assert_eq!(ens3.rx_bytes, 5000);
        assert_eq!(ens3.tx_bytes, 7000);
        assert_eq!(ens3.rx_errors, 1);
        assert_eq!(ens3.tx_errors, 2);
        assert!(!counts_toward_total("lo"));
        assert!(counts_toward_total("ens3"));
        assert!(counts_toward_total("tailscale0"));
    }

    #[test]
    fn parses_arm_cpuinfo() {
        let text = "processor\t: 0\nCPU implementer\t: 0x41\nCPU part\t: 0xd0c\n";
        let (m, v) = parse_cpuinfo(text);
        assert_eq!(m.as_deref(), Some("ARM Neoverse-N1"));
        assert_eq!(v.as_deref(), Some("ARM"));
    }

    #[test]
    fn root_fs_prefers_slash() {
        let mk = |m: &str, t: u64| Filesystem {
            device: "d".into(),
            mount: m.into(),
            fs_type: "ext4".into(),
            total: t,
            used: 0,
            available: t,
            used_pct: 0.0,
            removable: false,
        };
        let v = vec![mk("/data", 100), mk("/", 10)];
        assert_eq!(root_fs(&v).unwrap().mount, "/");
    }
}
