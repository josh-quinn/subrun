use std::fs;
use std::path::Path;

use tempfile::TempDir;

use subrun::container::{
    ContainerError, DEFAULT_SIDECAR_IMAGE, SIDECAR_READY_MARKER, SidecarGuard,
    build_sidecar_docker_args, build_target_docker_args, generate_sidecar_name,
    generate_target_name, validate_target_docker_args,
};
use subrun::launcher::DUMMY_API_KEY;
use subrun::proxy::ca::CaBundlePaths;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn sample_bundle() -> CaBundlePaths {
    CaBundlePaths {
        ca_pem_path: "/tmp/subrun-test/ca/subrun-ca.pem".into(),
        merged_bundle_path: "/tmp/subrun-test/ca/subrun-ca-bundle.pem".into(),
    }
}

#[test]
fn sidecar_names_are_unique_and_prefixed() {
    let a = generate_sidecar_name();
    let b = generate_sidecar_name();
    assert!(a.starts_with("subrun-net-"));
    assert!(b.starts_with("subrun-net-"));
    assert_ne!(a, b);
    assert_eq!(a.len(), "subrun-net-".len() + 32);

    let t1 = generate_target_name();
    let t2 = generate_target_name();
    assert!(t1.starts_with("subrun-target-"));
    assert_ne!(t1, t2);
}

#[test]
fn sidecar_docker_args_scope_net_admin_and_dnat_cleanly() {
    let argv = build_sidecar_docker_args("subrun-net-abc", DEFAULT_SIDECAR_IMAGE, 45123);
    assert_eq!(argv[0], "run");
    assert!(argv.contains(&"--rm".to_owned()));
    assert!(argv.contains(&"--name".to_owned()));
    assert!(argv.contains(&"subrun-net-abc".to_owned()));
    assert!(argv.contains(&"--cap-add=NET_ADMIN".to_owned()));
    assert!(argv.contains(&DEFAULT_SIDECAR_IMAGE.to_owned()));

    let script = argv.last().expect("sidecar script");
    assert!(script.contains("iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT"));
    assert!(script.contains("host.docker.internal"));
    assert!(script.contains(":45123"));
    assert!(script.contains(SIDECAR_READY_MARKER));

    for forbidden in [
        ".claude",
        ".copilot",
        ".gemini",
        ".aws",
        ".ssh",
        ".config",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
    ] {
        assert!(
            !argv.iter().any(|a| a.contains(forbidden)),
            "sidecar argv leaked {forbidden}: {argv:?}"
        );
    }
}

#[test]
fn target_docker_args_isolate_netns_ca_mounts_keys_and_name() {
    let bundle = sample_bundle();
    let user_args = args(&[
        "--rm",
        "-e",
        "FOO=bar",
        "kalilinux/kali-rolling:latest",
        "id",
    ]);
    let argv = build_target_docker_args(
        "subrun-net-abc",
        "subrun-target-xyz",
        &bundle,
        45124,
        &user_args,
    );

    assert_eq!(argv[0], "run");
    assert!(argv.contains(&"--network=container:subrun-net-abc".to_owned()));
    assert!(argv.contains(&"--name".to_owned()));
    assert!(argv.contains(&"subrun-target-xyz".to_owned()));
    assert!(argv.contains(&"/tmp/subrun-test/ca/subrun-ca.pem:/etc/subrun-ca.pem:ro".to_owned()));
    assert!(argv.contains(
        &"/tmp/subrun-test/ca/subrun-ca-bundle.pem:/etc/subrun-ca-bundle.pem:ro".to_owned()
    ));
    assert!(
        argv.contains(
            &"/tmp/subrun-test/ca/subrun-ca-bundle.pem:/etc/ssl/certs/ca-certificates.crt:ro"
                .to_owned()
        )
    );
    assert!(argv.contains(&format!("OPENAI_API_KEY={DUMMY_API_KEY}")));
    assert!(argv.contains(&format!("CODEX_API_KEY={DUMMY_API_KEY}")));
    assert!(argv.contains(&format!("ANTHROPIC_API_KEY={DUMMY_API_KEY}")));
    assert!(argv.contains(&format!("GEMINI_API_KEY={DUMMY_API_KEY}")));
    assert!(argv.contains(&"SSL_CERT_FILE=/etc/subrun-ca-bundle.pem".to_owned()));
    assert!(argv.contains(&"REQUESTS_CA_BUNDLE=/etc/subrun-ca-bundle.pem".to_owned()));
    assert!(argv.contains(&"CURL_CA_BUNDLE=/etc/subrun-ca-bundle.pem".to_owned()));
    assert!(argv.contains(&"NODE_EXTRA_CA_CERTS=/etc/subrun-ca.pem".to_owned()));
    assert!(argv.contains(&"NODE_USE_ENV_PROXY=1".to_owned()));
    assert!(argv.contains(&"HTTPS_PROXY=http://host.docker.internal:45124".to_owned()));
    assert!(argv.contains(&"HTTP_PROXY=http://host.docker.internal:45124".to_owned()));
    assert!(argv.contains(&"FOO=bar".to_owned()));

    assert!(!argv.iter().any(|a| a.contains("OPENAI_BASE_URL")));
    assert!(!argv.iter().any(|a| a.contains("ANTHROPIC_BASE_URL")));
    assert!(!argv.iter().any(|a| a.contains("--cap-add")));
    assert!(!argv.iter().any(|a| a.contains("--privileged")));
    for cred in [".claude", ".copilot", ".gemini", ".aws", ".ssh", ".config"] {
        assert!(!argv.iter().any(|a| a.contains(cred)));
    }

    // Preserves user-supplied --name (both separate and `=` forms).
    let named_args = args(&[
        "--rm",
        "--name",
        "my-artex",
        "artex:local",
        "-addr",
        ":8787",
    ]);
    let named_argv = build_target_docker_args(
        "subrun-net-abc",
        "subrun-target-xyz",
        &bundle,
        45124,
        &named_args,
    );
    assert!(!named_argv.contains(&"subrun-target-xyz".to_owned()));
    assert!(named_argv.contains(&"my-artex".to_owned()));

    let eq_named = args(&["--rm", "--name=my-artex", "artex:local"]);
    let eq_argv = build_target_docker_args(
        "subrun-net-abc",
        "subrun-target-xyz",
        &bundle,
        45124,
        &eq_named,
    );
    assert!(!eq_argv.contains(&"subrun-target-xyz".to_owned()));
}

#[test]
fn validate_target_docker_args_rejects_pre_image_bypasses_and_allows_post_image_cmds() {
    let home = Path::new("/Users/alice");

    // Empty / missing image.
    assert!(matches!(
        validate_target_docker_args(&[], Some(home)),
        Err(ContainerError::EmptyDockerArgs)
    ));
    assert!(matches!(
        validate_target_docker_args(&args(&["--rm", "-e", "FOO=bar"]), Some(home)),
        Err(ContainerError::MissingImage)
    ));

    // Safe container args after the image (or after `--`) must NOT be misclassified.
    assert!(
        validate_target_docker_args(
            &args(&[
                "--rm",
                "-e",
                &format!("OPENAI_API_KEY={DUMMY_API_KEY}"),
                "-v",
                "/tmp/workspace:/workspace:ro",
                "-v",
                "/Users/alice/projects/demo:/demo",
                "kalilinux/kali-rolling:latest",
                "sh",
                "-c",
                "echo -e OPENAI_API_KEY --privileged --network=host --name fake",
            ]),
            Some(home),
        )
        .is_ok()
    );

    assert!(
        validate_target_docker_args(
            &args(&["--rm", "--", "artex:local", "--privileged"]),
            Some(home),
        )
        .is_ok()
    );

    // Bare -e / --env and non-dummy KEY=val overrides for all 4 protected keys.
    for key in [
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
    ] {
        let non_dummy = format!("{key}=sk-real-secret");
        for bad in [
            args(&["-e", key, "alpine"]),
            args(&["--env", key, "alpine"]),
            args(&[&format!("--env={key}"), "alpine"]),
            args(&["-e", &non_dummy, "alpine"]),
            args(&["--env", &non_dummy, "alpine"]),
            args(&[&format!("--env={non_dummy}"), "alpine"]),
            args(&[&format!("-e{key}"), "alpine"]),
        ] {
            assert!(
                matches!(
                    validate_target_docker_args(&bad, Some(home)),
                    Err(ContainerError::ForbiddenArg(_))
                ),
                "expected rejection for {bad:?}"
            );
        }
    }

    // Env file, network escape, privileged, and cap-add bypasses.
    for bad in [
        args(&["--env-file", ".env", "alpine"]),
        args(&["--env-file=.env", "alpine"]),
        args(&["--network", "host", "alpine"]),
        args(&["--network=host", "alpine"]),
        args(&["--net", "bridge", "alpine"]),
        args(&["--net=none", "alpine"]),
        args(&["--privileged", "alpine"]),
        args(&["--cap-add=NET_ADMIN", "alpine"]),
        args(&["--cap-add", "NET_ADMIN", "alpine"]),
        args(&["--cap-add=CAP_NET_ADMIN", "alpine"]),
        args(&["--cap-add=ALL", "alpine"]),
        args(&["--cap-add", "all", "alpine"]),
    ] {
        assert!(
            matches!(
                validate_target_docker_args(&bad, Some(home)),
                Err(ContainerError::ForbiddenArg(_))
            ),
            "expected ForbiddenArg for {bad:?}"
        );
    }

    // Forbidden credential mounts: ancestors, home, /Users/<user>, all 6 dirs, descendants,
    // --volume, and --mount source=/src= aliases.
    for src in [
        "/",
        "/Users",
        "/Users/alice",
        "/Users/alice/",
        "/Users/alice/projects/..",
        "/Users/bob",
        "~",
        "$HOME",
        "${HOME}",
        "/Users/alice/.claude",
        "/Users/alice/.claude/settings.json",
        "/Users/alice/.copilot",
        "/Users/alice/.gemini",
        "/Users/alice/.aws",
        "/Users/alice/.ssh",
        "/Users/alice/.config",
        "~/.ssh",
        "$HOME/.aws",
    ] {
        let vol = format!("{src}:/mnt:ro");
        let mount_source = format!("type=bind,source={src},target=/mnt,readonly");
        let mount_src = format!("type=bind,src={src},dst=/mnt");
        for bad in [
            args(&["-v", &vol, "alpine"]),
            args(&["--volume", &vol, "alpine"]),
            args(&[&format!("--volume={vol}"), "alpine"]),
            args(&["--mount", &mount_source, "alpine"]),
            args(&[&format!("--mount={mount_src}"), "alpine"]),
        ] {
            assert!(
                matches!(
                    validate_target_docker_args(&bad, Some(home)),
                    Err(ContainerError::ForbiddenMount(_))
                ),
                "expected ForbiddenMount for {bad:?}"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sidecar_guard_cleanup_is_idempotent_and_drop_cleans_uncleaned_guards() {
    use std::os::unix::fs::PermissionsExt;

    let td = TempDir::new().expect("tempdir");
    let log_path = td.path().join("docker.log");
    let stub_path = td.path().join("docker-stub.sh");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\n",
        log_path.display()
    );
    fs::write(&stub_path, script).expect("write stub");
    fs::set_permissions(&stub_path, fs::Permissions::from_mode(0o755)).expect("chmod stub");

    // Explicit async cleanup runs once for target + sidecar; Drop does not double-invoke.
    let mut guard = SidecarGuard::new(
        "subrun-net-111".to_owned(),
        Some("subrun-target-222".to_owned()),
    )
    .with_docker_bin(&stub_path);
    guard.cleanup().await;
    assert!(guard.is_cleaned());
    guard.cleanup().await;
    drop(guard);

    let after_explicit = fs::read_to_string(&log_path).expect("read log");
    let lines: Vec<&str> = after_explicit.lines().collect();
    assert_eq!(
        lines,
        vec!["rm -f subrun-target-222", "rm -f subrun-net-111"]
    );

    // Dropping an uncleaned guard triggers synchronous best-effort removal once.
    {
        let _uncleaned =
            SidecarGuard::new("subrun-net-333".to_owned(), None).with_docker_bin(&stub_path);
    }
    let after_drop = fs::read_to_string(&log_path).expect("read log");
    let lines: Vec<&str> = after_drop.lines().collect();
    assert_eq!(
        lines,
        vec![
            "rm -f subrun-target-222",
            "rm -f subrun-net-111",
            "rm -f subrun-net-333",
        ]
    );
}
