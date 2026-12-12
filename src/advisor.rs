//! Deployment Capacity Advisor.
//!
//! Pure functions: given what the host has (total) and what is free right now
//! (available, using the worst value from recent history), estimate whether
//! common workloads fit. These are estimates from typical footprints, never a
//! guarantee that a workload will run or perform well.

use serde::Serialize;

use crate::util::{human_bytes, round1, round2};

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * MB;

pub const DISCLAIMER: &str = "Estimates are based on typical footprints and this host's current headroom. \
They are not a guarantee: real usage depends on traffic, data size, configuration and disk I/O, \
which InfraPulse cannot predict from hardware figures alone.";

#[derive(Debug, Clone)]
pub struct AdvisorInput {
    pub arch: String,
    pub logical_cores: usize,
    /// Average CPU usage over the history window (percent of all cores).
    pub cpu_avg_pct: f64,
    pub cpu_peak_pct: f64,
    pub mem_total: u64,
    pub mem_available: u64,
    /// Lowest available memory seen in the history window.
    pub mem_available_min: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub disk_total: u64,
    pub disk_available: u64,
    pub gpu: bool,
    /// Ids of known services already installed (docker, postgresql, nginx, redis, ollama).
    pub installed: Vec<String>,
    pub oci_shape: Option<String>,
    pub oci_ocpus: Option<f64>,
    pub history_samples: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdvisorReport {
    pub disclaimer: &'static str,
    pub capacity: Capacity,
    pub recommendations: Vec<Recommendation>,
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct Resources {
    pub cpu_cores: f64,
    pub mem_bytes: u64,
    pub disk_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capacity {
    /// What the guest OS sees in total.
    pub total: Resources,
    /// What is free right now (CPU: idle share over the history window).
    pub available: Resources,
    /// Kept back for the OS, page cache and spikes.
    pub reserve: Resources,
    /// available - reserve: what recommendations are sized against.
    pub headroom: Resources,
    pub cpu_avg_pct: f64,
    pub cpu_peak_pct: f64,
    pub history_samples: u32,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Requirements {
    pub cpu_cores_min: f64,
    pub cpu_cores_rec: f64,
    pub mem_min_bytes: u64,
    pub mem_rec_bytes: u64,
    pub disk_min_bytes: u64,
    pub disk_rec_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pressure {
    pub cpu_pct_after: f64,
    pub mem_pct_after: f64,
    pub disk_pct_after: f64,
    /// low | moderate | high
    pub level: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelTier {
    pub label: String,
    pub mem_bytes: u64,
    pub disk_bytes: u64,
    pub fits: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Recommendation {
    pub id: String,
    pub name: String,
    /// suitable | limited | not_recommended
    pub verdict: String,
    pub already_installed: bool,
    pub requirements: Requirements,
    pub pressure: Pressure,
    pub reasoning: Vec<String>,
    pub limitations: Vec<String>,
    pub model_tiers: Vec<ModelTier>,
}

struct Workload {
    id: &'static str,
    name: &'static str,
    req: Requirements,
    limitations: &'static [&'static str],
}

fn workloads() -> Vec<Workload> {
    let r = |cmin: f64, crec: f64, mmin: u64, mrec: u64, dmin: u64, drec: u64| Requirements {
        cpu_cores_min: cmin,
        cpu_cores_rec: crec,
        mem_min_bytes: mmin,
        mem_rec_bytes: mrec,
        disk_min_bytes: dmin,
        disk_rec_bytes: drec,
    };
    vec![
        Workload {
            id: "rust_api",
            name: "Rust API service",
            req: r(0.1, 0.5, 32 * MB, 128 * MB, 50 * MB, 512 * MB),
            limitations: &[
                "Build release binaries in CI or on another machine: compiling Rust on a small VM needs far more RAM and time than running the binary.",
                "Footprint grows with connection count, caches and any embedded database.",
            ],
        },
        Workload {
            id: "web_app",
            name: "Lightweight web application",
            req: r(0.1, 0.5, 64 * MB, 512 * MB, 200 * MB, 2 * GB),
            limitations: &[
                "Static sites served by Nginx cost almost nothing; server-rendered apps (Node.js, Python, PHP) commonly need 100-500 MB each.",
                "Public access needs HTTPS; see docs/ORACLE_CLOUD.md for networking.",
            ],
        },
        Workload {
            id: "postgresql",
            name: "PostgreSQL",
            req: r(0.5, 1.0, 256 * MB, GB, GB, 10 * GB),
            limitations: &[
                "Performance depends heavily on disk I/O (on OCI, the block volume performance setting), which InfraPulse does not measure.",
                "Size shared_buffers to roughly a quarter of the RAM you dedicate to it, and leave room for the page cache.",
                "Keep port 5432 bound to localhost or a private network.",
            ],
        },
        Workload {
            id: "redis",
            name: "Redis",
            req: r(0.1, 0.5, 64 * MB, 512 * MB, 100 * MB, GB),
            limitations: &[
                "The whole dataset lives in RAM: set maxmemory and an eviction policy so it cannot exhaust memory.",
                "Snapshots (RDB) briefly need extra memory and disk.",
                "Never expose port 6379 to the internet.",
            ],
        },
        Workload {
            id: "nginx",
            name: "Nginx (reverse proxy / static files)",
            req: r(0.05, 0.25, 16 * MB, 64 * MB, 50 * MB, 512 * MB),
            limitations: &[
                "Opening ports 80/443 publicly requires OCI Security List/NSG rules and host firewall changes; InfraPulse never does this for you.",
                "HTTPS certificates from public CAs normally require a domain name.",
            ],
        },
        Workload {
            id: "docker",
            name: "Docker workloads",
            req: r(0.25, 1.0, 256 * MB, GB, 5 * GB, 20 * GB),
            limitations: &[
                "Images, volumes and build cache grow over time; plan for periodic `docker system prune`.",
                "Published container ports bypass ufw rules because Docker manages iptables directly.",
                "Membership of the docker group is equivalent to root access.",
            ],
        },
        Workload {
            id: "ollama",
            name: "Ollama / local AI models",
            req: r(2.0, 3.0, 2 * GB, 6 * GB, 3 * GB, 10 * GB),
            limitations: &[
                "Model memory figures are rough estimates for 4-bit quantized models with default context; longer contexts need more.",
                "Loading a model that does not fit in RAM leads to heavy swapping or the OOM killer.",
            ],
        },
    ]
}

const OLLAMA_TIERS: &[(&str, u64, u64)] = &[
    ("1-2B parameters (4-bit)", 2 * GB, 2 * GB),
    ("3-4B parameters (4-bit)", 4 * GB, 3 * GB),
    ("7-8B parameters (4-bit)", 6 * GB, 5 * GB),
    ("13-14B parameters (4-bit)", 11 * GB, 9 * GB),
    ("30-34B parameters (4-bit)", 22 * GB, 20 * GB),
    ("70B parameters (4-bit)", 44 * GB, 40 * GB),
];

pub fn advise(input: &AdvisorInput) -> AdvisorReport {
    let cores = input.logical_cores.max(1) as f64;
    let mem_reserve = ((input.mem_total as f64 * 0.10) as u64).clamp(256 * MB, GB);
    let disk_reserve = ((input.disk_total as f64 * 0.05) as u64).clamp(GB, 10 * GB);
    let mem_basis = input.mem_available.min(input.mem_available_min.max(1));
    let cpu_free = round2(cores * (1.0 - input.cpu_avg_pct.clamp(0.0, 100.0) / 100.0));

    let headroom = Resources {
        cpu_cores: cpu_free,
        mem_bytes: mem_basis.saturating_sub(mem_reserve),
        disk_bytes: input.disk_available.saturating_sub(disk_reserve),
    };
    let capacity = Capacity {
        total: Resources { cpu_cores: cores, mem_bytes: input.mem_total, disk_bytes: input.disk_total },
        available: Resources { cpu_cores: cpu_free, mem_bytes: input.mem_available, disk_bytes: input.disk_available },
        reserve: Resources { cpu_cores: 0.0, mem_bytes: mem_reserve, disk_bytes: disk_reserve },
        headroom,
        cpu_avg_pct: round1(input.cpu_avg_pct),
        cpu_peak_pct: round1(input.cpu_peak_pct),
        history_samples: input.history_samples,
        notes: capacity_notes(input),
    };

    let recommendations = workloads()
        .into_iter()
        .map(|w| recommend(&w, input, &headroom, cores, mem_basis, mem_reserve, disk_reserve))
        .collect();

    AdvisorReport { disclaimer: DISCLAIMER, capacity, recommendations }
}

fn capacity_notes(i: &AdvisorInput) -> Vec<String> {
    let mut notes = Vec::new();
    if i.history_samples < 20 {
        notes.push("Little history collected yet; CPU headroom is based on only a few samples.".to_string());
    }
    if i.mem_available_min < i.mem_available {
        notes.push(format!(
            "Lowest available memory in the last hour was {}; sizing uses that lower figure.",
            human_bytes(i.mem_available_min as f64)
        ));
    }
    if i.swap_total == 0 {
        notes.push("No swap is configured. Memory spikes can trigger the OOM killer; a small swap file adds a safety margin.".to_string());
    } else if i.swap_used as f64 > i.swap_total as f64 * 0.5 {
        notes.push("More than half of swap is in use, which indicates memory pressure.".to_string());
    }
    match (&i.oci_shape, i.oci_ocpus) {
        (Some(shape), Some(ocpus)) => notes.push(format!(
            "OCI reports shape {shape} with {ocpus} OCPU(s). The guest OS sees {} logical CPU(s).",
            i.logical_cores
        )),
        (Some(shape), None) => notes.push(format!("OCI reports shape {shape}.")),
        _ => {}
    }
    notes.push(
        "Remaining tenancy capacity (including any Always Free allowance) is not visible from inside the VM. \
         Check Limits, Quotas and Usage in the OCI Console."
            .to_string(),
    );
    notes
}

fn recommend(
    w: &Workload,
    i: &AdvisorInput,
    h: &Resources,
    cores: f64,
    mem_basis: u64,
    mem_reserve: u64,
    disk_reserve: u64,
) -> Recommendation {
    let req = &w.req;
    let below_min = h.mem_bytes < req.mem_min_bytes || h.disk_bytes < req.disk_min_bytes || cores < req.cpu_cores_min;
    let below_rec = h.mem_bytes < req.mem_rec_bytes
        || h.disk_bytes < req.disk_rec_bytes
        || h.cpu_cores < req.cpu_cores_rec
        || cores < req.cpu_cores_rec;
    let verdict = if below_min {
        "not_recommended"
    } else if below_rec {
        "limited"
    } else {
        "suitable"
    };

    let mem_used = i.mem_total.saturating_sub(mem_basis);
    let disk_used = i.disk_total.saturating_sub(i.disk_available);
    let pct_after = |used: u64, add: u64, total: u64| {
        if total == 0 {
            100.0
        } else {
            round1((used + add) as f64 * 100.0 / total as f64)
        }
    };
    let cpu_after = round1((i.cpu_avg_pct + req.cpu_cores_rec / cores * 100.0).min(100.0));
    let mem_after = pct_after(mem_used, req.mem_rec_bytes, i.mem_total);
    let disk_after = pct_after(disk_used, req.disk_rec_bytes, i.disk_total);
    let worst = cpu_after.max(mem_after).max(disk_after);
    let level = if worst < 70.0 {
        "low"
    } else if worst < 85.0 {
        "moderate"
    } else {
        "high"
    };

    let mut reasoning = vec![
        format!(
            "Memory: {} usable after keeping {} in reserve; needs {} minimum, {} recommended.",
            human_bytes(h.mem_bytes as f64),
            human_bytes(mem_reserve as f64),
            human_bytes(req.mem_min_bytes as f64),
            human_bytes(req.mem_rec_bytes as f64)
        ),
        format!(
            "Disk: {} free on the root filesystem after a {} reserve; needs {} minimum, {} recommended.",
            human_bytes(h.disk_bytes as f64),
            human_bytes(disk_reserve as f64),
            human_bytes(req.disk_min_bytes as f64),
            human_bytes(req.disk_rec_bytes as f64)
        ),
        format!(
            "CPU: about {:.1} of {} core(s) idle on average; needs {}-{} core(s).",
            h.cpu_cores, cores, req.cpu_cores_min, req.cpu_cores_rec
        ),
    ];

    let mut limitations: Vec<String> = w.limitations.iter().map(|s| s.to_string()).collect();
    let already_installed = i.installed.iter().any(|x| x == w.id);
    if already_installed {
        limitations.insert(0, "Already installed on this host; the figures describe adding another workload of this kind.".to_string());
    }
    if i.arch == "aarch64" {
        match w.id {
            "docker" => limitations.push(
                "This is an ARM64 (aarch64) host: only images published for linux/arm64 run natively.".to_string(),
            ),
            "web_app" | "rust_api" => limitations.push(
                "ARM64 host: build or download linux-arm64 binaries and check native dependencies.".to_string(),
            ),
            _ => {}
        }
    }

    let mut model_tiers = Vec::new();
    if w.id == "ollama" {
        model_tiers = OLLAMA_TIERS
            .iter()
            .map(|(label, mem, disk)| ModelTier {
                label: label.to_string(),
                mem_bytes: *mem,
                disk_bytes: *disk,
                fits: h.mem_bytes >= *mem && h.disk_bytes >= *disk,
            })
            .collect();
        match model_tiers.iter().rev().find(|t| t.fits) {
            Some(t) => reasoning.push(format!("Largest model size that fits current headroom: {}.", t.label)),
            None => reasoning.push("No common model size fits the current memory and disk headroom.".to_string()),
        }
        if !i.gpu {
            limitations.insert(
                0,
                "No GPU detected: inference runs on the CPU and is slow, especially for 7B+ models.".to_string(),
            );
        }
    }

    Recommendation {
        id: w.id.to_string(),
        name: w.name.to_string(),
        verdict: verdict.to_string(),
        already_installed,
        requirements: w.req.clone(),
        pressure: Pressure {
            cpu_pct_after: cpu_after,
            mem_pct_after: mem_after,
            disk_pct_after: disk_after,
            level: level.to_string(),
        },
        reasoning,
        limitations,
        model_tiers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(cores: usize, mem_gb: u64, mem_avail_gb: u64, disk_avail_gb: u64) -> AdvisorInput {
        AdvisorInput {
            arch: "aarch64".into(),
            logical_cores: cores,
            cpu_avg_pct: 10.0,
            cpu_peak_pct: 30.0,
            mem_total: mem_gb * GB,
            mem_available: mem_avail_gb * GB,
            mem_available_min: mem_avail_gb * GB,
            swap_total: 0,
            swap_used: 0,
            disk_total: 100 * GB,
            disk_available: disk_avail_gb * GB,
            gpu: false,
            installed: vec![],
            oci_shape: Some("VM.Standard.A1.Flex".into()),
            oci_ocpus: Some(4.0),
            history_samples: 100,
        }
    }

    fn verdict(r: &AdvisorReport, id: &str) -> String {
        r.recommendations.iter().find(|x| x.id == id).unwrap().verdict.clone()
    }

    #[test]
    fn large_a1_host_fits_most_things() {
        let r = advise(&input(4, 24, 20, 80));
        assert_eq!(verdict(&r, "rust_api"), "suitable");
        assert_eq!(verdict(&r, "postgresql"), "suitable");
        assert_eq!(verdict(&r, "ollama"), "suitable");
        let ollama = r.recommendations.iter().find(|x| x.id == "ollama").unwrap();
        assert!(ollama.model_tiers.iter().any(|t| t.fits));
        assert!(ollama.limitations[0].contains("No GPU"));
    }

    #[test]
    fn micro_instance_cannot_run_ollama() {
        let r = advise(&input(2, 1, 0, 30));
        assert_eq!(verdict(&r, "ollama"), "not_recommended");
        assert_eq!(verdict(&r, "postgresql"), "not_recommended");
    }

    #[test]
    fn full_disk_blocks_docker() {
        let r = advise(&input(4, 24, 20, 3));
        assert_eq!(verdict(&r, "docker"), "not_recommended");
    }

    #[test]
    fn busy_cpu_limits_workloads() {
        let mut i = input(4, 24, 20, 80);
        i.cpu_avg_pct = 95.0;
        let r = advise(&i);
        assert_eq!(verdict(&r, "postgresql"), "limited");
    }

    #[test]
    fn always_mentions_tenancy_limits() {
        let r = advise(&input(4, 24, 20, 80));
        assert!(r.capacity.notes.iter().any(|n| n.contains("not visible from inside the VM")));
    }
}
