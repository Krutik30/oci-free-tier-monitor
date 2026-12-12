//! Process inventory read directly from /proc.
//!
//! Only the short process name (`comm`) is exposed, never the command line or
//! environment, because those often contain passwords or tokens.

use std::{collections::HashMap, time::Instant};

use serde::Serialize;

use crate::util::round1;

#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub user: String,
    pub state: String,
    /// Percent of one core, like `top` (can exceed 100 on multi-core hosts).
    pub cpu_pct: f64,
    pub mem_bytes: u64,
    pub mem_pct: f64,
    pub threads: u32,
    /// Unix seconds.
    pub started_at: u64,
}

/// Fields parsed from /proc/<pid>/stat.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcStat {
    pub name: String,
    pub state: char,
    pub ppid: u32,
    pub cpu_ticks: u64,
    pub threads: u32,
    pub start_ticks: u64,
    pub rss_pages: u64,
}

pub struct ProcessSampler {
    prev: HashMap<u32, u64>,
    prev_at: Option<Instant>,
    users: HashMap<u32, String>,
    users_loaded: Option<Instant>,
    clk_tck: f64,
    page_size: u64,
}

impl ProcessSampler {
    pub fn new() -> Self {
        let (clk_tck, page_size) = sysconf_values();
        Self { prev: HashMap::new(), prev_at: None, users: HashMap::new(), users_loaded: None, clk_tck, page_size }
    }

    /// Scan /proc. CPU percentages are relative to the previous scan.
    pub fn sample(&mut self, total_mem: u64, boot_time: u64) -> Vec<ProcessInfo> {
        if self.users_loaded.map(|t| t.elapsed().as_secs() > 600).unwrap_or(true) {
            self.users = load_users();
            self.users_loaded = Some(Instant::now());
        }
        let now = Instant::now();
        let elapsed = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };

        let mut current = HashMap::new();
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            let Some(st) = parse_stat(&text) else { continue };
            // Skip kernel threads (children of kthreadd) to keep the list useful.
            if pid == 2 || st.ppid == 2 {
                continue;
            }
            current.insert(pid, st.cpu_ticks);
            let cpu_pct = match (self.prev.get(&pid), elapsed > 0.0) {
                (Some(prev), true) => {
                    st.cpu_ticks.saturating_sub(*prev) as f64 / self.clk_tck / elapsed * 100.0
                }
                _ => 0.0,
            };
            let mem_bytes = st.rss_pages * self.page_size;
            let uid = owner_uid(&entry.path());
            out.push(ProcessInfo {
                pid,
                ppid: st.ppid,
                user: uid
                    .map(|u| self.users.get(&u).cloned().unwrap_or_else(|| u.to_string()))
                    .unwrap_or_else(|| "?".to_string()),
                name: st.name,
                state: state_label(st.state).to_string(),
                cpu_pct: round1(cpu_pct),
                mem_bytes,
                mem_pct: round1(crate::util::pct(mem_bytes, total_mem)),
                threads: st.threads,
                started_at: boot_time + (st.start_ticks as f64 / self.clk_tck) as u64,
            });
        }
        self.prev = current;
        self.prev_at = Some(now);
        out.sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct).then(b.mem_bytes.cmp(&a.mem_bytes)));
        out
    }
}

impl Default for ProcessSampler {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse /proc/<pid>/stat. The name is in parentheses and may contain spaces
/// or parentheses, so split at the last ')'.
pub fn parse_stat(text: &str) -> Option<ProcStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    // rest[0] is field 3 (state); field N is rest[N - 3].
    let num = |field: usize| -> Option<u64> { rest.get(field - 3)?.parse().ok() };
    Some(ProcStat {
        name,
        state: rest.first()?.chars().next()?,
        ppid: num(4)? as u32,
        cpu_ticks: num(14)? + num(15)?,
        threads: num(20)? as u32,
        start_ticks: num(22)?,
        rss_pages: num(24)?,
    })
}

fn state_label(c: char) -> &'static str {
    match c {
        'R' => "running",
        'S' => "sleeping",
        'D' => "disk wait",
        'Z' => "zombie",
        'T' | 't' => "stopped",
        'I' => "idle",
        _ => "other",
    }
}

fn load_users() -> HashMap<u32, String> {
    std::fs::read_to_string("/etc/passwd")
        .map(|t| {
            t.lines()
                .filter_map(|l| {
                    let mut f = l.split(':');
                    let name = f.next()?;
                    let uid = f.nth(1)?.parse().ok()?;
                    Some((uid, name.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
fn owner_uid(path: &std::path::Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.uid())
}

#[cfg(not(unix))]
fn owner_uid(_path: &std::path::Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn sysconf_values() -> (f64, u64) {
    // SAFETY: sysconf has no preconditions and only reads system constants.
    let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (if tck > 0 { tck as f64 } else { 100.0 }, if page > 0 { page as u64 } else { 4096 })
}

#[cfg(not(unix))]
fn sysconf_values() -> (f64, u64) {
    (100.0, 4096)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_with_spaces_in_name() {
        let line = "1234 (my (odd) proc) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 7 0 5000 1000000 300 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 1 0 0 0 0 0";
        let st = parse_stat(line).unwrap();
        assert_eq!(st.name, "my (odd) proc");
        assert_eq!(st.state, 'S');
        assert_eq!(st.ppid, 1);
        assert_eq!(st.cpu_ticks, 300);
        assert_eq!(st.threads, 7);
        assert_eq!(st.start_ticks, 5000);
        assert_eq!(st.rss_pages, 300);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_stat("nonsense").is_none());
    }
}
