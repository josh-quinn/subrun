#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Certificate, Client, Proxy};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use subrun::backend::Backend;
use subrun::bridge_transport::{
    BridgeTarget, BridgeTransportError, UnixTarget, bind_unix_listener_checked,
    serve_bridge_listen, serve_unix_listener,
};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, Usage,
};
use subrun::proxy::ca::CertificateAuthority;
use subrun::proxy::mitm::serve_mitm;
use subrun::proxy::router::build_router;

const SUBRUN_BIN: &str = env!("CARGO_BIN_EXE_subrun");

#[derive(Clone, Default)]
struct StreamingMockBackend;

impl Backend for StreamingMockBackend {
    async fn complete(
        &self,
        _req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(CanonicalEvent::TextDelta("Hello ".to_owned())))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::TextDelta("bridge!".to_owned())))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::Usage(Usage {
                    input_tokens: 10,
                    output_tokens: 4,
                })))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }))
                .await;
        });
        Ok(rx)
    }
}

fn free_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn make_private_dir(parent: &Path, name: &str) -> PathBuf {
    let dir = parent.join(name);
    std::fs::create_dir(&dir).expect("create private dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 private dir");
    dir
}

fn send_sigterm(pid: u32) {
    let status = Command::new("/bin/kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("invoke /bin/kill -TERM");
    assert!(status.success(), "/bin/kill -TERM {pid} failed: {status}");
}

fn is_pid_alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    !is_pid_alive(pid)
}

fn wait_for_stderr_line(
    stderr: std::process::ChildStderr,
    needle: &'static str,
    timeout: Duration,
) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut lines = reader.lines();
        while let Some(Ok(line)) = lines.next() {
            let matched = line.contains(needle);
            let _ = tx.send(line);
            if matched {
                // Keep draining stderr so child never blocks on a full pipe.
                for _ in lines.by_ref() {}
                return;
            }
        }
    });

    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(line) => {
                if line.contains(needle) {
                    return line;
                }
                seen.push(line);
            }
            Err(_) => break,
        }
    }
    panic!(
        "timed out waiting for stderr containing {needle:?}; saw:\n{}",
        seen.join("\n")
    );
}

#[tokio::test]
async fn cli_validation_rejects_invalid_modes_bounds_and_preserves_flag_order() {
    let td = TempDir::new().expect("tempdir");
    let sock = td.path().join("bad.sock");

    for args in [
        vec![
            "bridge-listen",
            "--bind",
            "127.0.0.1:0",
            "--exec",
            "true",
            "--max-connections",
            "0",
        ],
        vec!["bridge-listen", "--bind", "127.0.0.1:0"],
        vec![
            "bridge-listen",
            "--bind",
            "127.0.0.1:0",
            "--unix-connect",
            sock.to_str().unwrap(),
            "--exec",
            "true",
        ],
        vec![
            "serve",
            "--backend",
            "claude",
            "--unix-bind",
            sock.to_str().unwrap(),
            "--unix-mode",
            "0000",
        ],
        vec![
            "serve",
            "--backend",
            "claude",
            "--unix-bind",
            sock.to_str().unwrap(),
            "--unix-mode",
            "0666",
        ],
        vec![
            "serve",
            "--backend",
            "claude",
            "--unix-bind",
            sock.to_str().unwrap(),
            "--unix-mode",
            "0602",
        ],
    ] {
        let out = Command::new(SUBRUN_BIN)
            .args(&args)
            .output()
            .expect("run subrun");
        assert!(
            !out.status.success(),
            "expected failure for {args:?}, got success"
        );
    }

    // Passing --exec before --bind, --max-connections, and --verbose must not swallow sibling flags.
    let port = free_loopback_port();
    let mut child = Command::new(SUBRUN_BIN)
        .args([
            "bridge-listen",
            "--exec",
            "/bin/cat",
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--max-connections",
            "2",
            "--verbose",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bridge-listen");

    let stderr = child.stderr.take().expect("stderr");
    let _ = wait_for_stderr_line(stderr, "subrun bridge-listen ready", Duration::from_secs(5));

    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect bridge-listen");
    stream.write_all(b"flag-order-ok").await.expect("write");
    stream.shutdown().await.expect("shutdown write");
    let mut echoed = Vec::new();
    stream.read_to_end(&mut echoed).await.expect("read echo");
    assert_eq!(echoed, b"flag-order-ok");

    send_sigterm(child.id());
    let status = tokio::time::timeout(Duration::from_secs(5), async move {
        tokio::task::spawn_blocking(move || child.wait())
            .await
            .unwrap()
            .unwrap()
    })
    .await
    .expect("bridge-listen shutdown timeout");
    assert!(status.success(), "bridge-listen exited with {status}");
}

#[tokio::test]
async fn unix_socket_safety_permissions_stale_replacement_and_cleanup() {
    let td = TempDir::new().expect("tempdir");
    let dir = make_private_dir(td.path(), "socks");

    let regular = dir.join("regular.sock");
    std::fs::write(&regular, b"do-not-delete").expect("write regular");
    assert!(matches!(
        bind_unix_listener_checked(&regular, 0o600),
        Err(BridgeTransportError::RefusedNonSocket { .. })
    ));
    assert_eq!(std::fs::read(&regular).unwrap(), b"do-not-delete");

    let subdir = dir.join("dir.sock");
    std::fs::create_dir(&subdir).expect("create dir");
    assert!(matches!(
        bind_unix_listener_checked(&subdir, 0o600),
        Err(BridgeTransportError::RefusedNonSocket { .. })
    ));
    assert!(subdir.is_dir());

    let symlink = dir.join("link.sock");
    std::os::unix::fs::symlink(&regular, &symlink).expect("symlink");
    assert!(matches!(
        bind_unix_listener_checked(&symlink, 0o600),
        Err(BridgeTransportError::RefusedNonSocket { .. })
    ));
    assert_eq!(std::fs::read(&regular).unwrap(), b"do-not-delete");

    let sock = dir.join("subrun.sock");
    {
        let _stale = std::os::unix::net::UnixListener::bind(&sock).expect("create stale socket");
    }
    assert!(sock.exists());

    let (listener, guard) = bind_unix_listener_checked(&sock, 0o600).expect("replace stale socket");
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    drop(listener);
    guard.cleanup().await;
    assert!(!sock.exists());

    let (_listener, guard) = bind_unix_listener_checked(&sock, 0o600).expect("rebind socket");
    assert!(sock.exists());
    drop(guard);
    assert!(!sock.exists());
}

#[test]
fn serve_unix_bind_applies_0600_mode_and_cleans_socket_on_sigterm() {
    let td = TempDir::new().expect("tempdir");
    let dir = make_private_dir(td.path(), "serve");
    let sock = dir.join("serve.sock");

    let mut child = Command::new(SUBRUN_BIN)
        .args([
            "serve",
            "--backend",
            "claude",
            "--bind",
            "127.0.0.1:0",
            "--mitm-bind",
            "127.0.0.1:0",
            "--unix-bind",
            sock.to_str().unwrap(),
            "--unix-target",
            "http",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn subrun serve");

    let stderr = child.stderr.take().expect("stderr");
    let _ = wait_for_stderr_line(stderr, "Unix socket :", Duration::from_secs(5));

    assert!(sock.exists(), "expected unix socket to exist");
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    send_sigterm(child.id());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "subrun serve did not exit on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "subrun serve exited with {status}");
    assert!(!sock.exists(), "unix socket was not removed on SIGTERM");
}

#[tokio::test]
async fn bridge_listen_caps_concurrency_and_reaps_children_on_disconnect_and_shutdown() {
    let td = TempDir::new().expect("tempdir");
    let pid_file = td.path().join("started.pids");
    let script_path = td.path().join("hold.sh");
    let script = format!(
        "#!/bin/sh\necho \"$$\" >> '{}'\necho READY\nexec cat >/dev/null\n",
        pid_file.display()
    );
    std::fs::write(&script_path, script).expect("write helper script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod helper script");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server = tokio::spawn(serve_bridge_listen(
        listener,
        BridgeTarget::Exec(vec![script_path.to_string_lossy().into_owned()]),
        2,
        shutdown_rx,
    ));

    let mut c1 = AsyncBufReader::new(TcpStream::connect(addr).await.expect("c1"));
    let mut c2 = AsyncBufReader::new(TcpStream::connect(addr).await.expect("c2"));
    let mut line = String::new();
    c1.read_line(&mut line).await.expect("c1 ready");
    assert_eq!(line, "READY\n");
    line.clear();
    c2.read_line(&mut line).await.expect("c2 ready");
    assert_eq!(line, "READY\n");

    // Clients 3..=5 must be dropped immediately without spawning extra children.
    for _ in 0..3 {
        let mut extra = TcpStream::connect(addr).await.expect("extra connect");
        let mut buf = [0u8; 32];
        let n = tokio::time::timeout(Duration::from_secs(1), extra.read(&mut buf))
            .await
            .expect("overflow client should close promptly")
            .expect("read overflow");
        assert_eq!(n, 0, "expected overflow client to be dropped immediately");
    }

    tokio::time::sleep(Duration::from_millis(50)).await;
    let pids: Vec<u32> = std::fs::read_to_string(&pid_file)
        .expect("read pid file")
        .lines()
        .map(|l| l.trim().parse::<u32>().expect("parse pid"))
        .collect();
    assert_eq!(pids.len(), 2, "spawned past max_connections=2: {pids:?}");
    for &pid in &pids {
        assert!(is_pid_alive(pid), "expected active child {pid} to be alive");
    }

    drop(c1);
    drop(c2);
    for &pid in &pids {
        assert!(
            wait_for_pid_exit(pid, Duration::from_secs(2)).await,
            "child {pid} survived disconnect"
        );
    }

    // Verify shutdown deterministically kills and reaps an actively blocked child before returning.
    let mut c3 = AsyncBufReader::new(TcpStream::connect(addr).await.expect("c3"));
    line.clear();
    c3.read_line(&mut line).await.expect("c3 ready");
    assert_eq!(line, "READY\n");
    let all_pids: Vec<u32> = std::fs::read_to_string(&pid_file)
        .expect("read pid file")
        .lines()
        .map(|l| l.trim().parse::<u32>().expect("parse pid"))
        .collect();
    assert_eq!(all_pids.len(), 3);
    let blocked_pid = all_pids[2];
    assert!(is_pid_alive(blocked_pid));

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .expect("serve_bridge_listen did not shut down in time")
        .expect("server join")
        .expect("server ok");
    assert!(
        !is_pid_alive(blocked_pid),
        "blocked child {blocked_pid} was still alive after serve_bridge_listen returned"
    );
}

#[tokio::test]
async fn end_to_end_streaming_tls_mitm_over_stdio_and_unix_and_http_healthz() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let td = TempDir::new().expect("tempdir");
    let ca_dir = td.path().join("ca");
    let sock_dir = make_private_dir(td.path(), "socks");
    let mitm_sock = sock_dir.join("mitm.sock");
    let http_sock = sock_dir.join("http.sock");

    let ca = Arc::new(CertificateAuthority::generate().expect("generate CA"));
    let bundle = ca.write_bundle(&ca_dir).expect("write CA bundle");
    let reqwest_ca = Certificate::from_pem(&std::fs::read(&bundle.ca_pem_path).unwrap()).unwrap();
    let router = build_router(Arc::new(StreamingMockBackend), BackendId::Claude);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mitm_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mitm");
    let mitm_port = mitm_listener.local_addr().unwrap().port();
    let mitm_task = tokio::spawn(serve_mitm(
        mitm_listener,
        Arc::clone(&ca),
        router.clone(),
        shutdown_rx.clone(),
    ));

    let (unix_mitm_listener, unix_mitm_guard) =
        bind_unix_listener_checked(&mitm_sock, 0o600).expect("bind unix mitm");
    let unix_mitm_task = tokio::spawn(serve_unix_listener(
        unix_mitm_listener,
        UnixTarget::Mitm,
        Arc::clone(&ca),
        router.clone(),
        None,
        shutdown_rx.clone(),
    ));

    let (unix_http_listener, unix_http_guard) =
        bind_unix_listener_checked(&http_sock, 0o600).expect("bind unix http");
    let unix_http_task = tokio::spawn(serve_unix_listener(
        unix_http_listener,
        UnixTarget::Http,
        Arc::clone(&ca),
        router,
        None,
        shutdown_rx.clone(),
    ));

    // 1. Streaming TLS MITM through `subrun bridge-listen --exec "<subrun> bridge-stdio --connect <mitm_addr>"`.
    let stdio_listen_port = free_loopback_port();
    let exec_cmd = format!("'{SUBRUN_BIN}' bridge-stdio --connect 127.0.0.1:{mitm_port}");
    let mut stdio_bridge = Command::new(SUBRUN_BIN)
        .args([
            "bridge-listen",
            "--bind",
            &format!("127.0.0.1:{stdio_listen_port}"),
            "--exec",
            &exec_cmd,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bridge-listen --exec");
    let stderr = stdio_bridge.stderr.take().expect("stderr");
    let _ = wait_for_stderr_line(stderr, "subrun bridge-listen ready", Duration::from_secs(5));

    let stdio_client = Client::builder()
        .proxy(Proxy::https(format!("http://127.0.0.1:{stdio_listen_port}")).unwrap())
        .add_root_certificate(reqwest_ca.clone())
        .build()
        .unwrap();
    let sse_stdio = stdio_client
        .post("https://api.openai.com/v1/chat/completions")
        .bearer_auth("sk-subrun-local")
        .json(&json!({
            "model": "gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream via stdio"}]
        }))
        .send()
        .await
        .expect("stdio MITM request")
        .text()
        .await
        .expect("stdio MITM body");
    assert!(sse_stdio.contains("\"content\":\"Hello \""), "{sse_stdio}");
    assert!(sse_stdio.contains("\"content\":\"bridge!\""), "{sse_stdio}");
    assert!(sse_stdio.contains("data: [DONE]"), "{sse_stdio}");

    send_sigterm(stdio_bridge.id());
    let stdio_status = tokio::time::timeout(Duration::from_secs(5), async move {
        tokio::task::spawn_blocking(move || stdio_bridge.wait())
            .await
            .unwrap()
            .unwrap()
    })
    .await
    .expect("stdio bridge shutdown timeout");
    assert!(stdio_status.success());

    // 2. Streaming TLS MITM through `serve_unix_listener(Mitm)` <-> `bridge-listen --unix-connect`.
    let unix_mitm_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unix_mitm_port = unix_mitm_tcp.local_addr().unwrap().port();
    let unix_mitm_bridge = tokio::spawn(serve_bridge_listen(
        unix_mitm_tcp,
        BridgeTarget::Unix(mitm_sock.clone()),
        8,
        shutdown_rx.clone(),
    ));

    let unix_client = Client::builder()
        .proxy(Proxy::https(format!("http://127.0.0.1:{unix_mitm_port}")).unwrap())
        .add_root_certificate(reqwest_ca)
        .build()
        .unwrap();
    let sse_unix = unix_client
        .post("https://api.openai.com/v1/chat/completions")
        .bearer_auth("sk-subrun-local")
        .json(&json!({
            "model": "gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream via unix"}]
        }))
        .send()
        .await
        .expect("unix MITM request")
        .text()
        .await
        .expect("unix MITM body");
    assert!(sse_unix.contains("\"content\":\"Hello \""), "{sse_unix}");
    assert!(sse_unix.contains("\"content\":\"bridge!\""), "{sse_unix}");
    assert!(sse_unix.contains("data: [DONE]"), "{sse_unix}");

    // 3. Plaintext HTTP `/healthz` through `serve_unix_listener(Http)` <-> `bridge-listen --unix-connect`.
    let unix_http_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unix_http_port = unix_http_tcp.local_addr().unwrap().port();
    let unix_http_bridge = tokio::spawn(serve_bridge_listen(
        unix_http_tcp,
        BridgeTarget::Unix(http_sock.clone()),
        8,
        shutdown_rx,
    ));
    let health: Value = Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{unix_http_port}/healthz"))
        .send()
        .await
        .expect("unix healthz request")
        .json()
        .await
        .expect("unix healthz json");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["backend"], "claude");

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        let _ = mitm_task.await;
        let _ = unix_mitm_task.await;
        let _ = unix_http_task.await;
        let _ = unix_mitm_bridge.await;
        let _ = unix_http_bridge.await;
    })
    .await;

    unix_mitm_guard.cleanup().await;
    unix_http_guard.cleanup().await;
    assert!(!mitm_sock.exists());
    assert!(!http_sock.exists());
}

#[tokio::test]
async fn bridge_stdio_exits_promptly_on_upstream_first_eof_and_releases_permit() {
    let raw_response =
        b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope";

    let upstream = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let upstream_addr = upstream.local_addr().expect("upstream addr");
    let upstream_task = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut sock, _) = upstream.accept().await.expect("accept upstream");
            sock.write_all(raw_response).await.expect("write 405");
            sock.flush().await.expect("flush 405");
            sock.shutdown().await.expect("shutdown 405");
            drop(sock);
        }
    });

    // Direct `subrun bridge-stdio`: stdin stays open while upstream sends 405 and closes immediately.
    let mut direct = Command::new(SUBRUN_BIN)
        .args(["bridge-stdio", "--connect", &upstream_addr.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn bridge-stdio");
    let _held_stdin = direct.stdin.take().expect("keep stdin open");
    let mut stdout = direct.stdout.take().expect("stdout");

    let (body, status) = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut out = Vec::new();
            stdout.read_to_end(&mut out).expect("read stdout to EOF");
            let status = direct.wait().expect("wait bridge-stdio");
            (out, status)
        }),
    )
    .await
    .expect("bridge-stdio hung on upstream-first EOF")
    .expect("join direct");
    assert_eq!(body, raw_response);
    assert!(status.success(), "bridge-stdio exited with {status}");

    // Under `serve_bridge_listen` with max_connections=1, a second client must succeed immediately.
    let listen = TcpListener::bind("127.0.0.1:0").await.expect("bind listen");
    let listen_addr = listen.local_addr().expect("listen addr");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server = tokio::spawn(serve_bridge_listen(
        listen,
        BridgeTarget::Exec(vec![
            SUBRUN_BIN.to_owned(),
            "bridge-stdio".to_owned(),
            "--connect".to_owned(),
            upstream_addr.to_string(),
        ]),
        1,
        shutdown_rx,
    ));

    for idx in 0..2 {
        let mut client = TcpStream::connect(listen_addr)
            .await
            .expect("connect listen");
        let mut resp = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut resp))
            .await
            .unwrap_or_else(|_| panic!("client {idx} hung waiting for response/permit"))
            .expect("read resp");
        assert_eq!(resp, raw_response, "client {idx} got unexpected body");
        drop(client);
        // Yield briefly so the server task releases the permit before the next immediate attempt.
        if idx == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .expect("server shutdown timeout")
        .expect("server join")
        .expect("server ok");
    upstream_task.await.expect("upstream join");
}
