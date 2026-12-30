use std::net::IpAddr;

use subrun::proxy::sni::{
    MAX_CLIENT_HELLO_BYTES, MAX_CLIENT_HELLO_WIRE_BYTES, SniParseResult, parse_client_hello_sni,
};
use subrun::proxy::transparent::is_blocked_passthrough_ip;

fn build_record(major: u8, minor: u8, payload: &[u8]) -> Vec<u8> {
    let mut rec = Vec::with_capacity(5 + payload.len());
    rec.push(0x16);
    rec.push(major);
    rec.push(minor);
    rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    rec.extend_from_slice(payload);
    rec
}

fn build_sni_extension(entries: &[(u8, &[u8])]) -> Vec<u8> {
    let mut list = Vec::new();
    for (name_type, name_bytes) in entries {
        list.push(*name_type);
        list.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
        list.extend_from_slice(name_bytes);
    }

    let mut ext_data = Vec::with_capacity(2 + list.len());
    ext_data.extend_from_slice(&(list.len() as u16).to_be_bytes());
    ext_data.extend_from_slice(&list);

    let mut ext = Vec::with_capacity(4 + ext_data.len());
    ext.extend_from_slice(&0x0000u16.to_be_bytes());
    ext.extend_from_slice(&(ext_data.len() as u16).to_be_bytes());
    ext.extend_from_slice(&ext_data);
    ext
}

fn build_client_hello_handshake(extensions: Option<&[u8]>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]); // legacy_version TLS 1.2
    body.extend_from_slice(&[0x42; 32]); // random
    body.push(0); // session_id_len
    body.extend_from_slice(&2u16.to_be_bytes()); // cipher_suites_len
    body.extend_from_slice(&[0x13, 0x01]); // TLS_AES_128_GCM_SHA256
    body.push(1); // compression_methods_len
    body.push(0); // null compression
    if let Some(ext) = extensions {
        body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
        body.extend_from_slice(ext);
    }

    let len = body.len();
    let mut hs = Vec::with_capacity(4 + len);
    hs.push(0x01); // ClientHello
    hs.push(((len >> 16) & 0xff) as u8);
    hs.push(((len >> 8) & 0xff) as u8);
    hs.push((len & 0xff) as u8);
    hs.extend_from_slice(&body);
    hs
}

fn build_client_hello_record(hostname: &str) -> Vec<u8> {
    let ext = build_sni_extension(&[(0x00, hostname.as_bytes())]);
    let hs = build_client_hello_handshake(Some(&ext));
    build_record(0x03, 0x01, &hs)
}

#[test]
fn parses_full_client_hello_and_normalizes_case_and_trailing_dot() {
    let rec = build_client_hello_record("API.OpenAI.COM.");
    assert_eq!(
        parse_client_hello_sni(&rec),
        SniParseResult::Found("api.openai.com".to_owned())
    );
}

#[test]
fn parses_single_record_and_multi_record_client_hello_one_byte_at_a_time() {
    let single = build_client_hello_record("api.anthropic.com");
    for i in 1..single.len() {
        assert_eq!(
            parse_client_hello_sni(&single[..i]),
            SniParseResult::NeedMoreBytes,
            "unexpected result at byte {i} of single record"
        );
    }
    assert_eq!(
        parse_client_hello_sni(&single),
        SniParseResult::Found("api.anthropic.com".to_owned())
    );

    // Split handshake across two records, cutting right through the 4-byte handshake header.
    let ext = build_sni_extension(&[(0x00, b"generativelanguage.googleapis.com")]);
    let hs = build_client_hello_handshake(Some(&ext));
    let mut fragmented = build_record(0x03, 0x03, &hs[..2]);
    fragmented.extend_from_slice(&build_record(0x03, 0x03, &hs[2..]));

    for i in 1..fragmented.len() {
        assert_eq!(
            parse_client_hello_sni(&fragmented[..i]),
            SniParseResult::NeedMoreBytes,
            "unexpected result at byte {i} of multi-record frame"
        );
    }
    assert_eq!(
        parse_client_hello_sni(&fragmented),
        SniParseResult::Found("generativelanguage.googleapis.com".to_owned())
    );
}

#[test]
fn returns_missing_sni_and_not_tls_cleanly() {
    assert_eq!(parse_client_hello_sni(&[]), SniParseResult::NeedMoreBytes);
    assert_eq!(parse_client_hello_sni(b"G"), SniParseResult::NotTls);
    assert_eq!(
        parse_client_hello_sni(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n"),
        SniParseResult::NotTls
    );

    let no_ext = build_record(0x03, 0x03, &build_client_hello_handshake(None));
    assert_eq!(parse_client_hello_sni(&no_ext), SniParseResult::MissingSni);

    let mut empty_sni_ext = Vec::new();
    empty_sni_ext.extend_from_slice(&0x0000u16.to_be_bytes());
    empty_sni_ext.extend_from_slice(&0u16.to_be_bytes());
    let empty_sni = build_record(
        0x03,
        0x03,
        &build_client_hello_handshake(Some(&empty_sni_ext)),
    );
    assert_eq!(
        parse_client_hello_sni(&empty_sni),
        SniParseResult::MissingSni
    );

    let non_host_ext = build_sni_extension(&[(0x01, b"ignored")]);
    let non_host = build_record(
        0x03,
        0x03,
        &build_client_hello_handshake(Some(&non_host_ext)),
    );
    assert_eq!(
        parse_client_hello_sni(&non_host),
        SniParseResult::MissingSni
    );
}

#[test]
fn rejects_malformed_frames_oversized_payloads_and_invalid_hostnames() {
    // Non-ClientHello handshake message type (ServerHello = 0x02).
    let mut server_hello = vec![0x02, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00];
    assert!(matches!(
        parse_client_hello_sni(&build_record(0x03, 0x03, &server_hello)),
        SniParseResult::Malformed(_)
    ));

    // Odd cipher_suites_len.
    server_hello.clear();
    let mut odd_cs = vec![0x03, 0x03];
    odd_cs.extend_from_slice(&[0u8; 32]);
    odd_cs.push(0); // session_id_len
    odd_cs.extend_from_slice(&3u16.to_be_bytes()); // odd length
    odd_cs.extend_from_slice(&[0x13, 0x01, 0x00]);
    odd_cs.push(1);
    odd_cs.push(0);
    let mut hs_odd = vec![0x01, 0x00, 0x00, odd_cs.len() as u8];
    hs_odd.extend_from_slice(&odd_cs);
    assert!(matches!(
        parse_client_hello_sni(&build_record(0x03, 0x03, &hs_odd)),
        SniParseResult::Malformed(_)
    ));

    // Truncated inner body inside a syntactically complete TLS record.
    let truncated = build_record(
        0x03,
        0x03,
        &[0x01, 0x00, 0x00, 0x05, 0x03, 0x03, 0x00, 0x00, 0x00],
    );
    assert!(matches!(
        parse_client_hello_sni(&truncated),
        SniParseResult::Malformed(_)
    ));

    // Oversized handshake payload (> 16 KiB).
    let huge_header = build_record(
        0x03,
        0x03,
        &[
            0x01,
            (((MAX_CLIENT_HELLO_BYTES + 1) >> 16) & 0xff) as u8,
            (((MAX_CLIENT_HELLO_BYTES + 1) >> 8) & 0xff) as u8,
            ((MAX_CLIENT_HELLO_BYTES + 1) & 0xff) as u8,
        ],
    );
    assert!(matches!(
        parse_client_hello_sni(&huge_header),
        SniParseResult::Malformed(_)
    ));

    // Oversized wire buffer (> 20 KiB) composed of tiny 1-byte payload records.
    let mut wire_flood = Vec::with_capacity(MAX_CLIENT_HELLO_WIRE_BYTES + 64);
    let dummy_hs = build_client_hello_handshake(None);
    while wire_flood.len() <= MAX_CLIENT_HELLO_WIRE_BYTES {
        wire_flood.extend_from_slice(&build_record(0x03, 0x03, &dummy_hs[..1]));
    }
    assert!(matches!(
        parse_client_hello_sni(&wire_flood),
        SniParseResult::Malformed(_)
    ));

    // Invalid SNI hostnames.
    for bad in [
        "",
        "bad host.com",
        "bad\x00.com",
        "bad\x07.com",
        "bad/path.com",
        "api.openai.com:443",
        "ünicode.example.com",
        ".leading.com",
        "empty..label.com",
        "-bad.com",
        "bad-.com",
    ] {
        let rec = build_client_hello_record(bad);
        assert!(
            matches!(parse_client_hello_sni(&rec), SniParseResult::Malformed(_)),
            "expected Malformed for SNI {bad:?}"
        );
    }

    // Invalid record version and zero length.
    assert!(matches!(
        parse_client_hello_sni(&[0x16, 0x04, 0x00, 0x00, 0x05]),
        SniParseResult::Malformed(_)
    ));
    assert!(matches!(
        parse_client_hello_sni(&[0x16, 0x03, 0x03, 0x00, 0x00]),
        SniParseResult::Malformed(_)
    ));
}

#[test]
fn blocked_passthrough_ip_rejects_internal_orbstack_and_mapped_addresses() {
    let blocked = [
        "127.0.0.1",
        "::1",
        "0.0.0.0",
        "0.250.250.254",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.1.1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:0.250.250.254",
        "224.0.0.1",
        "255.255.255.255",
    ];
    for s in blocked {
        let ip: IpAddr = s.parse().unwrap();
        assert!(
            is_blocked_passthrough_ip(ip),
            "expected {s} to be blocked for passthrough"
        );
    }

    for s in ["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"] {
        let ip: IpAddr = s.parse().unwrap();
        assert!(
            !is_blocked_passthrough_ip(ip),
            "expected public IP {s} to be allowed for passthrough"
        );
    }
}
