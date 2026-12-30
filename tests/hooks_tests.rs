use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use tempfile::TempDir;

use subrun::hooks::{
    HookError, base64_encode, build_electron_args, merge_node_options, merge_pythonpath, sha256,
    spki_pin_sha256_base64, write_tier3_hooks,
};
use subrun::proxy::ca::CertificateAuthority;

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[test]
fn merge_node_options_handles_empty_existing_spaces_and_idempotency() {
    let simple = Path::new("/tmp/subrun/subrun-node-hook.cjs");
    assert_eq!(
        merge_node_options(None, simple),
        "--require /tmp/subrun/subrun-node-hook.cjs"
    );
    assert_eq!(
        merge_node_options(Some("   "), simple),
        "--require /tmp/subrun/subrun-node-hook.cjs"
    );
    assert_eq!(
        merge_node_options(Some("--max-old-space-size=256"), simple),
        "--max-old-space-size=256 --require /tmp/subrun/subrun-node-hook.cjs"
    );

    let once = merge_node_options(Some("--max-old-space-size=256"), simple);
    assert_eq!(merge_node_options(Some(&once), simple), once);
    assert_eq!(
        merge_node_options(Some("--require=/tmp/subrun/subrun-node-hook.cjs"), simple),
        "--require=/tmp/subrun/subrun-node-hook.cjs"
    );

    let spaced = Path::new("/tmp/my hooks/subrun-node-hook.cjs");
    assert_eq!(
        merge_node_options(None, spaced),
        "--require \"/tmp/my hooks/subrun-node-hook.cjs\""
    );
    let spaced_merged = merge_node_options(Some("--enable-source-maps"), spaced);
    assert_eq!(
        spaced_merged,
        "--enable-source-maps --require \"/tmp/my hooks/subrun-node-hook.cjs\""
    );
    assert_eq!(
        merge_node_options(Some(&spaced_merged), spaced),
        spaced_merged
    );
}

#[test]
fn merge_pythonpath_handles_empty_colons_existing_and_idempotency() {
    let hook_dir = Path::new("/tmp/subrun/py_hooks");
    assert_eq!(merge_pythonpath(None, hook_dir), "/tmp/subrun/py_hooks");
    assert_eq!(merge_pythonpath(Some(""), hook_dir), "/tmp/subrun/py_hooks");
    assert_eq!(
        merge_pythonpath(Some(":::"), hook_dir),
        "/tmp/subrun/py_hooks"
    );
    assert_eq!(
        merge_pythonpath(Some("/opt/a:/opt/b"), hook_dir),
        "/tmp/subrun/py_hooks:/opt/a:/opt/b"
    );
    assert_eq!(
        merge_pythonpath(Some(":/opt/a::/opt/b:"), hook_dir),
        "/tmp/subrun/py_hooks:/opt/a:/opt/b"
    );
    assert_eq!(
        merge_pythonpath(Some("/opt/a:/tmp/subrun/py_hooks:/opt/b"), hook_dir),
        "/opt/a:/tmp/subrun/py_hooks:/opt/b"
    );
}

#[test]
fn sha256_base64_and_spki_pin_match_standard_vectors_and_openssl() {
    // FIPS 180-4 SHA-256 vectors.
    assert_eq!(
        hex_encode(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex_encode(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex_encode(&sha256(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    let multi_block = vec![b'a'; 128];
    assert_eq!(
        hex_encode(&sha256(&multi_block)),
        "6836cf13bac400e9105071cd6af47084dfacad4e5e302c94bfed24e013afb73e"
    );

    // RFC 4648 base64 vectors.
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");

    // Malformed DER fails cleanly instead of panicking.
    assert!(matches!(
        spki_pin_sha256_base64(&[]),
        Err(HookError::InvalidDer(_))
    ));
    assert!(matches!(
        spki_pin_sha256_base64(&[0x30, 0x80, 0x00, 0x00]),
        Err(HookError::InvalidDer(_))
    ));
    assert!(matches!(
        spki_pin_sha256_base64(&[0x31, 0x01, 0x00]),
        Err(HookError::InvalidDer(_))
    ));

    let ca = CertificateAuthority::generate().expect("generate CA");
    let rust_pin = spki_pin_sha256_base64(ca.ca_cert_der()).expect("compute SPKI pin");

    if Command::new("openssl").arg("version").output().is_ok() {
        let mut x509 = Command::new("openssl")
            .args(["x509", "-inform", "DER", "-pubkey", "-noout"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn openssl x509");
        x509.stdin
            .as_mut()
            .unwrap()
            .write_all(ca.ca_cert_der())
            .expect("write cert DER");
        let x509_out = x509.wait_with_output().expect("wait openssl x509");
        assert!(
            x509_out.status.success(),
            "openssl x509 failed: {}",
            String::from_utf8_lossy(&x509_out.stderr)
        );

        let mut pkey = Command::new("openssl")
            .args(["pkey", "-pubin", "-outform", "der"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn openssl pkey");
        pkey.stdin
            .as_mut()
            .unwrap()
            .write_all(&x509_out.stdout)
            .expect("write pubkey PEM");
        let pkey_out = pkey.wait_with_output().expect("wait openssl pkey");
        assert!(
            pkey_out.status.success(),
            "openssl pkey failed: {}",
            String::from_utf8_lossy(&pkey_out.stderr)
        );

        let expected = base64_encode(&sha256(&pkey_out.stdout));
        assert_eq!(rust_pin, expected);

        // Verify all allowlisted leaf certs share one consistent leaf SPKI pin distinct from CA.
        let openai_leaf = ca
            .leaf_cert_der(subrun::domain::TargetHost::OpenAi)
            .expect("openai leaf");
        let anthropic_leaf = ca
            .leaf_cert_der(subrun::domain::TargetHost::Anthropic)
            .expect("anthropic leaf");
        let gemini_leaf = ca
            .leaf_cert_der(subrun::domain::TargetHost::Gemini)
            .expect("gemini leaf");
        let openai_pin = spki_pin_sha256_base64(&openai_leaf).expect("openai leaf pin");
        let anthropic_pin = spki_pin_sha256_base64(&anthropic_leaf).expect("anthropic leaf pin");
        let gemini_pin = spki_pin_sha256_base64(&gemini_leaf).expect("gemini leaf pin");
        assert_eq!(openai_pin, anthropic_pin);
        assert_eq!(openai_pin, gemini_pin);
        assert_ne!(
            openai_pin, rust_pin,
            "leaf key must stay distinct from CA key"
        );
    }
}

#[test]
fn build_electron_args_is_deterministic_and_skips_duplicates() {
    let args = build_electron_args(8788, "AbCdEfPin==", &[]);
    assert_eq!(
        args,
        vec![
            "--proxy-server=http://127.0.0.1:8788",
            "--proxy-bypass-list=127.0.0.1;localhost",
            "--ignore-certificate-errors-spki-list=AbCdEfPin==",
        ]
    );

    let existing = vec![
        "--proxy-server=http://127.0.0.1:9999".to_owned(),
        "--disable-gpu".to_owned(),
    ];
    let filtered = build_electron_args(8788, "AbCdEfPin==", &existing);
    assert_eq!(
        filtered,
        vec![
            "--proxy-bypass-list=127.0.0.1;localhost",
            "--ignore-certificate-errors-spki-list=AbCdEfPin==",
        ]
    );
}

#[test]
fn generated_python_and_node_hooks_parse_and_behave_safely() {
    let td = TempDir::new().expect("tempdir");
    let ca = CertificateAuthority::generate().expect("generate CA");
    let bundle = ca.write_bundle(td.path()).expect("write CA bundle");
    let artifacts = write_tier3_hooks(td.path(), &bundle.merged_bundle_path).expect("write hooks");

    assert_ne!(
        artifacts.python_hook_dir,
        td.path(),
        "PYTHONPATH hook dir must be isolated from CA PEM directory"
    );
    assert!(!artifacts.python_hook_dir.join("subrun-ca.pem").exists());
    assert!(
        !artifacts
            .python_hook_dir
            .join("subrun-ca-bundle.pem")
            .exists()
    );

    let sitecustomize = artifacts.python_hook_dir.join("sitecustomize.py");
    let py_check = Command::new("python3")
        .args(["-m", "py_compile"])
        .arg(&sitecustomize)
        .output()
        .expect("run python3 -m py_compile");
    assert!(
        py_check.status.success(),
        "sitecustomize.py failed py_compile: {}",
        String::from_utf8_lossy(&py_check.stderr)
    );

    // Even when SSL_CERT_FILE is completely unset, sitecustomize.py retains the baked CA path.
    let merged_str = bundle.merged_bundle_path.to_string_lossy().into_owned();
    let py_runtime = Command::new("python3")
        .env("PYTHONPATH", &artifacts.python_hook_dir)
        .env_remove("SSL_CERT_FILE")
        .args([
            "-c",
            "import ssl, sys; sys.modules.pop('certifi', None); import sitecustomize; print(sitecustomize._SUBRUN_CA_PATH); ctx = ssl.create_default_context(); assert ctx is not None",
        ])
        .output()
        .expect("run python3 sitecustomize check");
    assert!(
        py_runtime.status.success(),
        "python runtime check failed: {}",
        String::from_utf8_lossy(&py_runtime.stderr)
    );
    let stdout = String::from_utf8_lossy(&py_runtime.stdout);
    assert_eq!(stdout.trim(), merged_str);

    // Verify shadowed downstream sitecustomize.py (such as Homebrew Python's) still runs first.
    let downstream_dir = td.path().join("downstream_py");
    let extra_site = td.path().join("extra_site_packages");
    std::fs::create_dir_all(&downstream_dir).expect("create downstream_py");
    std::fs::create_dir_all(&extra_site).expect("create extra_site_packages");
    std::fs::write(
        extra_site.join("certifi.py"),
        "def where():\n    return '/orig/cacert.pem'\n",
    )
    .expect("write stub certifi.py");
    std::fs::write(
        downstream_dir.join("sitecustomize.py"),
        format!(
            "import sys\nsys.path.append({:?})\n",
            extra_site.to_string_lossy()
        ),
    )
    .expect("write downstream sitecustomize.py");
    let merged_py_path = merge_pythonpath(
        Some(&downstream_dir.to_string_lossy()),
        &artifacts.python_hook_dir,
    );
    let chain_out = Command::new("python3")
        .env("PYTHONPATH", &merged_py_path)
        .env_remove("SSL_CERT_FILE")
        .args(["-c", "import certifi; print(certifi.where())"])
        .output()
        .expect("run python3 chained sitecustomize check");
    assert!(
        chain_out.status.success(),
        "chained sitecustomize check failed: {}",
        String::from_utf8_lossy(&chain_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&chain_out.stdout).trim(),
        merged_str
    );

    // Check Node syntax and symbol flag installation when `node` is present.
    if Command::new("node").arg("--version").output().is_ok() {
        let node_check = Command::new("node")
            .arg("--check")
            .arg(&artifacts.node_hook_path)
            .output()
            .expect("run node --check");
        assert!(
            node_check.status.success(),
            "subrun-node-hook.cjs failed node --check: {}",
            String::from_utf8_lossy(&node_check.stderr)
        );

        let node_run = Command::new("node")
            .arg("-r")
            .arg(&artifacts.node_hook_path)
            .args([
                "-e",
                "if (!globalThis[Symbol.for('subrun.nodeHookInstalled')]) process.exit(2);",
            ])
            .output()
            .expect("run node preload check");
        assert!(
            node_run.status.success(),
            "node hook did not set sentinel symbol: {}",
            String::from_utf8_lossy(&node_run.stderr)
        );
    }
}
