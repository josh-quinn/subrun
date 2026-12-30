use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use clap::ValueEnum;
use thiserror::Error;

use crate::domain::TargetHost;
use crate::proxy::transparent::is_blocked_passthrough_ip;

pub const DEFAULT_PF_ANCHOR: &str = "com.subrun.transparent";
pub const DEFAULT_TRANSPARENT_PORT: u16 = 8443;

/// Allowlisted upstream AI hosts eligible for macOS Tier 5 transparent redirection.
pub const ALLOWLISTED_AI_HOSTS: &[&str] = &[
    TargetHost::OpenAi.as_str(),
    TargetHost::Anthropic.as_str(),
    TargetHost::Gemini.as_str(),
];

/// IPv6 handling policy for macOS `pf` Tier 5 rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PfIpv6Mode {
    /// Block outbound IPv6 TCP/443 to allowlisted AI host IPs (forces IPv4 interception path).
    Drop,
    /// Emit IPv4 redirection rules only and leave IPv6 untouched.
    Ignore,
}

#[derive(Debug, Error)]
pub enum PfAnchorError {
    #[error("invalid pf anchor name '{0}': must match ^[A-Za-z0-9._/-]+$")]
    InvalidAnchorName(String),
    #[error("invalid transparent port {0}: expected 1..=65535")]
    InvalidPort(u16),
    #[error(
        "at least one public allowlisted IPv4 address is required (wildcard redirection is forbidden)"
    )]
    EmptyIpv4Targets,
    #[error("refusing to redirect non-public/blocked IP address {0}")]
    BlockedIp(IpAddr),
}

/// Configuration for generating a scoped macOS `pf` Tier 5 anchor ruleset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PfAnchorConfig {
    pub anchor_name: String,
    pub transparent_port: u16,
    pub exclude_uid: u32,
    pub ipv4_targets: Vec<Ipv4Addr>,
    pub ipv6_targets: Vec<Ipv6Addr>,
    pub ipv6_mode: PfIpv6Mode,
}

/// Validates a `pf` anchor name against strict safe characters.
pub fn validate_anchor_name(name: &str) -> Result<(), PfAnchorError> {
    let valid = !name.is_empty()
        && !name.starts_with('/')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    if !valid {
        return Err(PfAnchorError::InvalidAnchorName(name.to_owned()));
    }
    Ok(())
}

/// Validates and deduplicates IPv4 targets, rejecting loopback/private/link-local/multicast IPs.
pub fn validate_redirect_ipv4s(ips: &[Ipv4Addr]) -> Result<Vec<Ipv4Addr>, PfAnchorError> {
    let mut set = BTreeSet::new();
    for &ip in ips {
        let addr = IpAddr::V4(ip);
        if is_blocked_passthrough_ip(addr) {
            return Err(PfAnchorError::BlockedIp(addr));
        }
        set.insert(ip);
    }
    if set.is_empty() {
        return Err(PfAnchorError::EmptyIpv4Targets);
    }
    Ok(set.into_iter().collect())
}

/// Validates and deduplicates IPv6 targets, rejecting loopback/ULA/link-local/mapped IPs.
pub fn validate_redirect_ipv6s(ips: &[Ipv6Addr]) -> Result<Vec<Ipv6Addr>, PfAnchorError> {
    let mut set = BTreeSet::new();
    for &ip in ips {
        let addr = IpAddr::V6(ip);
        if is_blocked_passthrough_ip(addr) {
            return Err(PfAnchorError::BlockedIp(addr));
        }
        set.insert(ip);
    }
    Ok(set.into_iter().collect())
}

/// Renders a macOS `pf` anchor ruleset scoped strictly to allowlisted AI host IPs on TCP/443.
///
/// Design invariants:
/// - Never emits wildcard `to any port 443` redirection; only validated public AI IPs appear.
/// - Excludes `exclude_uid` (the UID running `subrun serve --transparent-bind`) via `user != <uid>`
///   to prevent outbound proxy self-redirection loops.
/// - Output is accepted directly by `/sbin/pfctl -nvf -` on macOS.
pub fn render_pf_anchor_rules(cfg: &PfAnchorConfig) -> Result<String, PfAnchorError> {
    validate_anchor_name(&cfg.anchor_name)?;
    if cfg.transparent_port == 0 {
        return Err(PfAnchorError::InvalidPort(cfg.transparent_port));
    }
    let ipv4s = validate_redirect_ipv4s(&cfg.ipv4_targets)?;
    let ipv6s = validate_redirect_ipv6s(&cfg.ipv6_targets)?;

    let v4_list = ipv4s
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");

    let mut out = String::new();
    out.push_str(&format!(
        "# subrun macOS Tier 5 pf anchor: {}\n",
        cfg.anchor_name
    ));
    out.push_str(&format!(
        "# Scoped strictly to allowlisted AI API hosts: {}\n",
        ALLOWLISTED_AI_HOSTS.join(", ")
    ));
    out.push_str(&format!("table <subrun_ai_hosts> const {{ {v4_list} }}\n"));
    if cfg.ipv6_mode == PfIpv6Mode::Drop && !ipv6s.is_empty() {
        let v6_list = ipv6s
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "table <subrun_ai_hosts_v6> const {{ {v6_list} }}\n"
        ));
    }
    out.push_str(&format!(
        "rdr pass on lo0 inet proto tcp from any to <subrun_ai_hosts> port 443 -> 127.0.0.1 port {}\n",
        cfg.transparent_port
    ));
    out.push_str(&format!(
        "pass out route-to (lo0 127.0.0.1) inet proto tcp from any to <subrun_ai_hosts> port 443 user != {} keep state\n",
        cfg.exclude_uid
    ));
    out.push_str(&format!(
        "block drop out quick inet proto udp from any to <subrun_ai_hosts> port 443 user != {}\n",
        cfg.exclude_uid
    ));
    if cfg.ipv6_mode == PfIpv6Mode::Drop && !ipv6s.is_empty() {
        out.push_str(&format!(
            "block out quick inet6 proto tcp from any to <subrun_ai_hosts_v6> port 443 user != {}\n",
            cfg.exclude_uid
        ));
        out.push_str(&format!(
            "block drop out quick inet6 proto udp from any to <subrun_ai_hosts_v6> port 443 user != {}\n",
            cfg.exclude_uid
        ));
    }

    Ok(out)
}

/// Returns the exact idempotent `pfctl` teardown command for flushing a subrun anchor.
pub fn render_pf_flush_command(anchor_name: &str) -> Result<Vec<String>, PfAnchorError> {
    validate_anchor_name(anchor_name)?;
    Ok(vec![
        "/sbin/pfctl".to_owned(),
        "-a".to_owned(),
        anchor_name.to_owned(),
        "-F".to_owned(),
        "all".to_owned(),
    ])
}

/// Resolves current public IPv4 and IPv6 addresses for the 3 allowlisted AI API hosts.
pub async fn resolve_allowlisted_ai_ips() -> (Vec<Ipv4Addr>, Vec<Ipv6Addr>) {
    let mut v4 = BTreeSet::new();
    let mut v6 = BTreeSet::new();

    for host in ALLOWLISTED_AI_HOSTS {
        if let Ok(addrs) = tokio::net::lookup_host((*host, 443)).await {
            for sock in addrs {
                let ip = sock.ip();
                if is_blocked_passthrough_ip(ip) {
                    continue;
                }
                match ip {
                    IpAddr::V4(addr) => {
                        v4.insert(addr);
                    }
                    IpAddr::V6(addr) => {
                        v6.insert(addr);
                    }
                }
            }
        }
    }

    (v4.into_iter().collect(), v6.into_iter().collect())
}
