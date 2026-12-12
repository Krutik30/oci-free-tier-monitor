//! Oracle Cloud Infrastructure detection.
//!
//! Three levels of certainty are reported separately:
//! * `verified`  - the OCI instance metadata service (IMDSv2) answered.
//! * `inferred`  - DMI data says "OracleCloud.com" but metadata was unavailable.
//! * `not_detected` / `disabled`.
//!
//! Tenancy-level information (quotas, remaining Always Free allowance, other
//! instances) is NOT visible from inside a VM and is never guessed here.
//! Sensitive metadata (SSH keys, user_data, tags, tenancy/compartment ids)
//! is deliberately dropped.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::{config::OciMode, httpc, util::read_trim};

const IMDS_ADDR: &str = "169.254.169.254:80";
const DMI_ASSET_TAG: &str = "/sys/class/dmi/id/chassis_asset_tag";

#[derive(Debug, Clone, Serialize, Default)]
pub struct OciReport {
    /// verified | inferred | not_detected | disabled | pending
    pub status: String,
    pub evidence: Vec<String>,
    pub instance: Option<OciInstance>,
    pub vnics: Vec<OciVnic>,
    pub error: Option<String>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OciInstance {
    pub display_name: Option<String>,
    pub shape: Option<String>,
    pub ocpus: Option<f64>,
    pub memory_gb: Option<f64>,
    pub networking_bandwidth_gbps: Option<f64>,
    pub region: Option<String>,
    pub canonical_region: Option<String>,
    pub availability_domain: Option<String>,
    pub fault_domain: Option<String>,
    pub state: Option<String>,
    /// Epoch milliseconds, as returned by OCI.
    pub time_created: Option<i64>,
    pub instance_id: Option<String>,
    pub image_id: Option<String>,
    /// The shape is one that Oracle offers under Always Free. This says nothing
    /// about whether this particular instance or tenancy is within free limits.
    pub always_free_eligible_shape: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OciVnic {
    pub private_ip: Option<String>,
    pub subnet_cidr: Option<String>,
    pub virtual_router_ip: Option<String>,
    pub mac: Option<String>,
}

pub fn pending() -> OciReport {
    OciReport { status: "pending".into(), ..Default::default() }
}

pub async fn detect(mode: OciMode) -> OciReport {
    let now = crate::util::now_ts();
    if mode == OciMode::Off {
        return OciReport { status: "disabled".into(), checked_at: now, ..Default::default() };
    }
    let mut evidence = Vec::new();
    let dmi_oci = read_trim(DMI_ASSET_TAG).map(|t| t == "OracleCloud.com").unwrap_or(false);
    if dmi_oci {
        evidence.push("DMI chassis asset tag is OracleCloud.com".to_string());
    }
    if mode == OciMode::Auto && !dmi_oci {
        return OciReport { status: "not_detected".into(), evidence, checked_at: now, ..Default::default() };
    }

    let auth = [("Authorization", "Bearer Oracle")];
    let timeout = Duration::from_secs(3);
    match httpc::get_tcp(IMDS_ADDR, "/opc/v2/instance/", &auth, timeout).await {
        Ok(resp) if resp.ok() => match resp.json() {
            Ok(v) => {
                evidence.push("Instance metadata service (IMDSv2) responded".to_string());
                let vnics = match httpc::get_tcp(IMDS_ADDR, "/opc/v2/vnics/", &auth, timeout).await {
                    Ok(r) if r.ok() => r.json().map(|v| parse_vnics(&v)).unwrap_or_default(),
                    _ => Vec::new(),
                };
                OciReport {
                    status: "verified".into(),
                    evidence,
                    instance: Some(parse_instance(&v)),
                    vnics,
                    error: None,
                    checked_at: now,
                }
            }
            Err(e) => unverified(dmi_oci, evidence, format!("metadata was not valid JSON: {e}"), now),
        },
        Ok(resp) => unverified(dmi_oci, evidence, format!("metadata service returned HTTP {}", resp.status), now),
        Err(e) => unverified(dmi_oci, evidence, format!("metadata service unreachable: {e}"), now),
    }
}

fn unverified(dmi_oci: bool, evidence: Vec<String>, error: String, now: i64) -> OciReport {
    OciReport {
        status: if dmi_oci { "inferred" } else { "not_detected" }.into(),
        evidence,
        instance: None,
        vnics: Vec::new(),
        error: Some(error),
        checked_at: now,
    }
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn parse_instance(v: &Value) -> OciInstance {
    let shape = s(v, "shape");
    let cfg = v.get("shapeConfig");
    let num = |k: &str| cfg.and_then(|c| c.get(k)).and_then(Value::as_f64);
    OciInstance {
        display_name: s(v, "displayName"),
        always_free_eligible_shape: matches!(
            shape.as_deref(),
            Some("VM.Standard.A1.Flex") | Some("VM.Standard.E2.1.Micro")
        ),
        shape,
        ocpus: num("ocpus"),
        memory_gb: num("memoryInGBs"),
        networking_bandwidth_gbps: num("networkingBandwidthInGbps"),
        region: s(v, "region"),
        canonical_region: s(v, "canonicalRegionName"),
        availability_domain: s(v, "availabilityDomain"),
        fault_domain: s(v, "faultDomain"),
        state: s(v, "state"),
        time_created: v.get("timeCreated").and_then(Value::as_i64),
        instance_id: s(v, "id").map(|id| mask_ocid(&id)),
        image_id: s(v, "image").map(|id| mask_ocid(&id)),
    }
}

fn parse_vnics(v: &Value) -> Vec<OciVnic> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .map(|n| OciVnic {
                    private_ip: s(n, "privateIp"),
                    subnet_cidr: s(n, "subnetCidrBlock"),
                    virtual_router_ip: s(n, "virtualRouterIp"),
                    mac: s(n, "macAddr"),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Show only the resource type and the last 6 characters of an OCID.
pub fn mask_ocid(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 12 {
        return "…".to_string();
    }
    let kind: String = id.split('.').take(2).collect::<Vec<_>>().join(".");
    let tail: String = chars[chars.len() - 6..].iter().collect();
    format!("{kind}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_redacts_instance() {
        let v: Value = serde_json::json!({
            "id": "ocid1.instance.oc1.iad.anuwcljrabcdefghijklmnop123456",
            "displayName": "vm1",
            "shape": "VM.Standard.A1.Flex",
            "shapeConfig": {"ocpus": 4.0, "memoryInGBs": 24.0},
            "region": "iad",
            "availabilityDomain": "Uocm:US-ASHBURN-AD-1",
            "metadata": {"ssh_authorized_keys": "ssh-ed25519 AAAA secret"},
            "timeCreated": 1700000000000_i64
        });
        let i = parse_instance(&v);
        assert_eq!(i.shape.as_deref(), Some("VM.Standard.A1.Flex"));
        assert!(i.always_free_eligible_shape);
        assert_eq!(i.ocpus, Some(4.0));
        assert_eq!(i.instance_id.as_deref(), Some("ocid1.instance…123456"));
        let json = serde_json::to_string(&i).unwrap();
        assert!(!json.contains("ssh-ed25519"));
    }

    #[test]
    fn masks_short_ids() {
        assert_eq!(mask_ocid("short"), "…");
    }
}
