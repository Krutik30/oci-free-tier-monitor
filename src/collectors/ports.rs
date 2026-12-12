//! Listening TCP sockets from /proc/net/tcp{,6}, mapped to processes where
//! the service user is allowed to see them (other users' sockets show no PID
//! unless InfraPulse runs with extra privileges, which it does not by default).

use std::collections::HashMap;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ListeningPort {
    pub proto: String,
    pub address: String,
    pub port: u16,
    /// loopback | all_interfaces | specific
    pub exposure: String,
    pub pid: Option<u32>,
    pub process: Option<String>,
}

pub fn listening_ports() -> Vec<ListeningPort> {
    let mut sockets = Vec::new();
    for (file, proto) in [("/proc/net/tcp", "tcp"), ("/proc/net/tcp6", "tcp6")] {
        if let Ok(text) = std::fs::read_to_string(file) {
            sockets.extend(parse_proc_net_tcp(&text).into_iter().map(|s| (proto, s)));
        }
    }
    let owners = socket_owners();
    let mut out: Vec<ListeningPort> = sockets
        .into_iter()
        .map(|(proto, (address, port, inode))| {
            let owner = owners.get(&inode);
            ListeningPort {
                proto: proto.to_string(),
                exposure: exposure(&address).to_string(),
                address,
                port,
                pid: owner.map(|o| o.0),
                process: owner.map(|o| o.1.clone()),
            }
        })
        .collect();
    out.sort_by(|a, b| a.port.cmp(&b.port).then(a.proto.cmp(&b.proto)));
    out.dedup_by(|a, b| a.port == b.port && a.address == b.address && a.proto == b.proto);
    out
}

pub fn exposure(addr: &str) -> &'static str {
    match addr {
        "0.0.0.0" | "::" => "all_interfaces",
        a if a.starts_with("127.") || a == "::1" || a == "::ffff:127.0.0.1" => "loopback",
        _ => "specific",
    }
}

/// Returns (address, port, inode) for sockets in LISTEN state (0A).
pub fn parse_proc_net_tcp(text: &str) -> Vec<(String, u16, u64)> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 10 || f[3] != "0A" {
                return None;
            }
            let (addr_hex, port_hex) = f[1].split_once(':')?;
            let port = u16::from_str_radix(port_hex, 16).ok()?;
            let inode = f[9].parse().ok()?;
            Some((decode_addr(addr_hex)?, port, inode))
        })
        .collect()
}

/// /proc/net/tcp stores addresses as 32-bit words in host (little-endian) order.
fn decode_addr(hex: &str) -> Option<String> {
    let words: Option<Vec<u32>> = (0..hex.len() / 8)
        .map(|i| u32::from_str_radix(hex.get(i * 8..i * 8 + 8)?, 16).ok())
        .collect();
    let words = words?;
    match words.len() {
        1 => Some(std::net::Ipv4Addr::from(words[0].to_le_bytes()).to_string()),
        4 => {
            let mut bytes = [0u8; 16];
            for (i, w) in words.iter().enumerate() {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            let v6 = std::net::Ipv6Addr::from(bytes);
            Some(match v6.to_ipv4_mapped() {
                Some(v4) => format!("::ffff:{v4}"),
                None => v6.to_string(),
            })
        }
        _ => None,
    }
}

/// inode -> (pid, comm) for sockets in processes we can inspect.
fn socket_owners() -> HashMap<u64, (u32, String)> {
    let mut map = HashMap::new();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return map;
    };
    for p in procs.flatten() {
        let Some(pid) = p.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        let mut name: Option<String> = None;
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else { continue };
            let t = target.to_string_lossy();
            if let Some(inode) = t.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                if let Ok(inode) = inode.parse::<u64>() {
                    let comm = name.get_or_insert_with(|| {
                        crate::util::read_trim(p.path().join("comm")).unwrap_or_default()
                    });
                    map.entry(inode).or_insert((pid, comm.clone()));
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_listeners() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000   997        0 12345 1 0000000000000000 100 0 0 10 0
   1: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 222 1 0000000000000000 100 0 0 10 0
   2: 0100007F:9C40 0100007F:1F90 01 00000000:00000000 00:00000000 00000000   997        0 333 1 0000000000000000 100 0 0 10 0
";
        let v = parse_proc_net_tcp(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], ("127.0.0.1".to_string(), 8080, 12345));
        assert_eq!(v[1], ("0.0.0.0".to_string(), 22, 222));
        assert_eq!(exposure("127.0.0.1"), "loopback");
        assert_eq!(exposure("0.0.0.0"), "all_interfaces");
        assert_eq!(exposure("10.0.0.5"), "specific");
    }

    #[test]
    fn decodes_ipv6_any_and_loopback() {
        assert_eq!(decode_addr("00000000000000000000000000000000").unwrap(), "::");
        assert_eq!(decode_addr("00000000000000000000000001000000").unwrap(), "::1");
    }
}
