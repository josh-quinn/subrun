use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

use subrun::macos_tier5::{
    DEFAULT_PF_ANCHOR, PfAnchorConfig, PfIpv6Mode, render_pf_anchor_rules, render_pf_flush_command,
    validate_anchor_name,
};
use subrun::proxy::ca::CertificateAuthority;
use subrun::rootless::{
    RootlessEngine, build_rootless_container_docker_args, build_rootless_exec_plan,
};

#[test]
fn rootless_exec_plan_builds_unprivileged_commands_without_cap_net_admin() {
    let dir = TempDir::new().unwrap();
    let ca = CertificateAuthority::generate().unwrap();
    let bundle = ca.write_bundle(dir.path()).unwrap();
    let cmd = vec![
        "curl".to_owned(),
        "https://api.openai.com/v1/models".to_owned(),
    ];

    let slirp =
        build_rootless_exec_plan(RootlessEngine::Slirp4netns, 8788, 8443, &bundle, &cmd).unwrap();
    assert_eq!(slirp.program, "deploy/linux/rootless-netns.sh");
    assert!(slirp.args.contains(&"slirp4netns".to_owned()));
    assert!(slirp.args.contains(&"8443".to_owned()));
    assert!(
        slirp
            .env
            .iter()
            .any(|(k, v)| k == "OPENAI_API_KEY" && v == "sk-subrun-local")
    );
    assert!(
        slirp
            .env
            .iter()
            .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://10.0.2.2:8788")
    );

    let graftcp =
        build_rootless_exec_plan(RootlessEngine::Graftcp, 8788, 8443, &bundle, &cmd).unwrap();
    assert_eq!(graftcp.program, "graftcp");
    assert_eq!(
        graftcp.args,
        vec![
            "-s",
            "127.0.0.1",
            "-p",
            "8788",
            "--",
            "curl",
            "https://api.openai.com/v1/models"
        ]
    );
    assert!(
        graftcp
            .env
            .iter()
            .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://127.0.0.1:8788")
    );

    assert!(build_rootless_exec_plan(RootlessEngine::Auto, 8788, 8443, &bundle, &[]).is_err());
    assert!(build_rootless_exec_plan(RootlessEngine::Auto, 0, 8443, &bundle, &cmd).is_err());
    assert!(build_rootless_exec_plan(RootlessEngine::Auto, 8788, 0, &bundle, &cmd).is_err());
}

#[test]
fn rootless_container_drops_all_caps_and_enforces_hardening_invariants() {
    let dir = TempDir::new().unwrap();
    let ca = CertificateAuthority::generate().unwrap();
    let bundle = ca.write_bundle(dir.path()).unwrap();
    let home = Path::new("/Users/tester");

    let args = build_rootless_container_docker_args(
        "subrun-target-test",
        &bundle,
        18787,
        18788,
        &[
            "--rm".to_owned(),
            "alpine:3.20".to_owned(),
            "true".to_owned(),
        ],
        Some(home),
    )
    .unwrap();

    assert!(args.contains(&"--cap-drop=ALL".to_owned()));
    assert!(args.contains(&"--security-opt=no-new-privileges:true".to_owned()));
    assert!(!args.iter().any(|a| a.contains("NET_ADMIN")));
    assert!(!args.iter().any(|a| a.starts_with("--network=container:")));
    assert!(args.contains(&"OPENAI_BASE_URL=http://host.docker.internal:18787/v1".to_owned()));
    assert!(args.contains(&"HTTPS_PROXY=http://host.docker.internal:18788".to_owned()));

    // Fail-closed hardening still rejects --privileged, --cap-add=NET_ADMIN, real API keys, credential mounts
    assert!(
        build_rootless_container_docker_args(
            "t",
            &bundle,
            18787,
            18788,
            &["--privileged".to_owned(), "alpine".to_owned()],
            Some(home),
        )
        .is_err()
    );
    assert!(
        build_rootless_container_docker_args(
            "t",
            &bundle,
            18787,
            18788,
            &["--cap-add=NET_ADMIN".to_owned(), "alpine".to_owned()],
            Some(home),
        )
        .is_err()
    );
    assert!(
        build_rootless_container_docker_args(
            "t",
            &bundle,
            18787,
            18788,
            &[
                "-e".to_owned(),
                "OPENAI_API_KEY=sk-live-secret".to_owned(),
                "alpine".to_owned()
            ],
            Some(home),
        )
        .is_err()
    );
    assert!(
        build_rootless_container_docker_args(
            "t",
            &bundle,
            18787,
            18788,
            &[
                "-v".to_owned(),
                "/Users/tester/.claude:/mnt".to_owned(),
                "alpine".to_owned()
            ],
            Some(home),
        )
        .is_err()
    );
}

#[test]
fn macos_pf_rules_scope_strictly_to_public_ai_ips_and_reject_blocked_addrs() {
    let cfg = PfAnchorConfig {
        anchor_name: DEFAULT_PF_ANCHOR.to_owned(),
        transparent_port: 8443,
        exclude_uid: 501,
        ipv4_targets: vec![
            Ipv4Addr::new(160, 79, 104, 10),
            Ipv4Addr::new(104, 18, 6, 192),
            Ipv4Addr::new(104, 18, 6, 192), // duplicate deduplicated
        ],
        ipv6_targets: vec!["2606:4700::6812:6c0".parse::<Ipv6Addr>().unwrap()],
        ipv6_mode: PfIpv6Mode::Drop,
    };

    let rules = render_pf_anchor_rules(&cfg).unwrap();
    assert!(rules.contains("table <subrun_ai_hosts> const { 104.18.6.192, 160.79.104.10 }"));
    assert!(rules.contains("rdr pass on lo0 inet proto tcp from any to <subrun_ai_hosts> port 443 -> 127.0.0.1 port 8443"));
    assert!(rules.contains("pass out route-to (lo0 127.0.0.1) inet proto tcp from any to <subrun_ai_hosts> port 443 user != 501 keep state"));
    assert!(rules.contains(
        "block out quick inet6 proto tcp from any to <subrun_ai_hosts_v6> port 443 user != 501"
    ));

    // On macOS hosts with /sbin/pfctl, validate exact kernel parser acceptance via dry-run `-nvf -`.
    #[cfg(target_os = "macos")]
    if Path::new("/sbin/pfctl").exists() {
        use std::io::Write;
        use std::process::Stdio;
        let mut child = Command::new("/sbin/pfctl")
            .args(["-nvf", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(rules.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "pfctl -nvf - rejected generated rules:\n{}\nstderr:\n{}",
            rules,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Reject wildcard / empty targets
    let empty_cfg = PfAnchorConfig {
        ipv4_targets: Vec::new(),
        ..cfg.clone()
    };
    assert!(render_pf_anchor_rules(&empty_cfg).is_err());

    // Reject loopback / private RFC1918 / link-local IPs
    for bad in [
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(10, 0, 0, 1),
        Ipv4Addr::new(192, 168, 1, 1),
        Ipv4Addr::new(169, 254, 169, 254),
    ] {
        let bad_cfg = PfAnchorConfig {
            ipv4_targets: vec![bad],
            ..cfg.clone()
        };
        assert!(
            render_pf_anchor_rules(&bad_cfg).is_err(),
            "expected {bad} to be rejected"
        );
    }

    // Anchor name validation & flush command
    assert!(validate_anchor_name("../etc/pf").is_err());
    assert!(validate_anchor_name("/abs").is_err());
    assert!(validate_anchor_name("bad;rm").is_err());
    assert_eq!(
        render_pf_flush_command(DEFAULT_PF_ANCHOR).unwrap(),
        vec!["/sbin/pfctl", "-a", "com.subrun.transparent", "-F", "all"]
    );
}

#[test]
fn deploy_scripts_support_dry_run_cleanly() {
    let rootless = Command::new("bash")
        .args([
            "deploy/linux/rootless-netns.sh",
            "--dry-run",
            "--engine",
            "slirp4netns",
            "--transparent-port",
            "8443",
            "--",
            "echo",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(
        rootless.status.success(),
        "rootless-netns.sh --dry-run failed: {}",
        String::from_utf8_lossy(&rootless.stderr)
    );
    let rootless_stdout = String::from_utf8_lossy(&rootless.stdout);
    assert!(rootless_stdout.contains("unshare -Urn"));
    assert!(rootless_stdout.contains("slirp4netns"));

    let pf_flush = Command::new("bash")
        .args(["deploy/macos/subrun-pf-redirect.sh", "--flush", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        pf_flush.status.success(),
        "subrun-pf-redirect.sh --flush --dry-run failed: {}",
        String::from_utf8_lossy(&pf_flush.stderr)
    );
    assert!(
        String::from_utf8_lossy(&pf_flush.stdout)
            .contains("/sbin/pfctl -a com.subrun.transparent -F all")
    );
}
