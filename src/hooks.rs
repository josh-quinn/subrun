use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

const NODE_HOOK_FILENAME: &str = "subrun-node-hook.cjs";
const PYTHON_HOOK_SUBDIR: &str = "py_hooks";
const PYTHON_HOOK_FILENAME: &str = "sitecustomize.py";

const NODE_HOOK_SOURCE: &str = r#"'use strict';
(() => {
  const k = Symbol.for('subrun.nodeHookInstalled');
  if (globalThis[k]) return;
  globalThis[k] = true;
  if (process.env.HTTPS_PROXY || process.env.HTTP_PROXY) {
    try {
      const undici = require('undici');
      if (
        undici &&
        typeof undici.setGlobalDispatcher === 'function' &&
        typeof undici.EnvHttpProxyAgent === 'function'
      ) {
        undici.setGlobalDispatcher(new undici.EnvHttpProxyAgent());
      }
    } catch (_) {}
  }
})();
"#;

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

const SHA256_H0: [u32; 8] = [
    0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab,
    0x5be0_cd19,
];

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Debug, Error)]
pub enum HookError {
    #[error("io error writing Tier 3 hook artifact: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid X.509 DER certificate: {0}")]
    InvalidDer(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookArtifacts {
    pub node_hook_path: PathBuf,
    pub python_hook_dir: PathBuf,
}

/// Writes ephemeral Node.js preload and Python `sitecustomize.py` Tier 3 hook files.
///
/// The Python hook lives in a dedicated subdirectory so `PYTHONPATH` never exposes CA PEM files.
pub fn write_tier3_hooks(base_dir: &Path, ca_bundle_path: &Path) -> Result<HookArtifacts, HookError> {
    fs::create_dir_all(base_dir)?;

    let node_hook_path = base_dir.join(NODE_HOOK_FILENAME);
    write_public_file(&node_hook_path, NODE_HOOK_SOURCE.as_bytes())?;

    let python_hook_dir = base_dir.join(PYTHON_HOOK_SUBDIR);
    fs::create_dir_all(&python_hook_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&python_hook_dir, fs::Permissions::from_mode(0o755))?;
    }

    let python_source = render_python_sitecustomize(ca_bundle_path);
    write_public_file(
        &python_hook_dir.join(PYTHON_HOOK_FILENAME),
        python_source.as_bytes(),
    )?;

    Ok(HookArtifacts {
        node_hook_path,
        python_hook_dir,
    })
}

/// Appends `--require <hook_path>` to `NODE_OPTIONS` idempotently while preserving existing flags.
pub fn merge_node_options(existing: Option<&str>, hook_path: &Path) -> String {
    let raw_path = hook_path.to_string_lossy();
    let formatted_path = format_node_option_path(&raw_path);
    let directive = format!("--require {formatted_path}");

    let trimmed = existing.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return directive;
    }

    if node_options_has_require(trimmed, &raw_path) {
        return trimmed.to_owned();
    }

    format!("{trimmed} {directive}")
}

/// Prepends `hook_dir` to `PYTHONPATH` idempotently without empty or duplicate `:` separators.
pub fn merge_pythonpath(existing: Option<&str>, hook_dir: &Path) -> String {
    let dir_str = hook_dir.to_string_lossy();
    let segments: Vec<&str> = existing
        .unwrap_or("")
        .split(':')
        .filter(|s| !s.is_empty())
        .collect();

    if segments.iter().any(|s| *s == dir_str.as_ref()) {
        return segments.join(":");
    }

    if segments.is_empty() {
        return dir_str.into_owned();
    }

    let mut merged = Vec::with_capacity(segments.len() + 1);
    merged.push(dir_str.as_ref());
    merged.extend(segments);
    merged.join(":")
}

/// Computes the Chromium `--ignore-certificate-errors-spki-list` pin for an X.509 DER certificate.
pub fn spki_pin_sha256_base64(cert_der: &[u8]) -> Result<String, HookError> {
    let spki = extract_spki_der(cert_der)?;
    Ok(base64_encode(&sha256(spki)))
}

/// Extracts the raw DER TLV bytes of `TBSCertificate.subjectPublicKeyInfo`.
pub fn extract_spki_der(cert_der: &[u8]) -> Result<&[u8], HookError> {
    let outer = read_der_tlv(cert_der, 0)?;
    if outer.tag != 0x30 {
        return Err(HookError::InvalidDer("outer Certificate is not SEQUENCE"));
    }
    if outer.next != cert_der.len() {
        return Err(HookError::InvalidDer("trailing bytes after Certificate"));
    }

    let tbs = read_der_tlv(outer.body, 0)?;
    if tbs.tag != 0x30 {
        return Err(HookError::InvalidDer("TBSCertificate is not SEQUENCE"));
    }

    let mut offset = 0;
    // Skip optional explicit [0] version tag if present.
    let first = read_der_tlv(tbs.body, offset)?;
    if first.tag == 0xA0 {
        offset = first.next;
    }

    // Skip mandatory fields: serialNumber, signature, issuer, validity, subject.
    for _ in 0..5 {
        offset = read_der_tlv(tbs.body, offset)?.next;
    }

    let spki = read_der_tlv(tbs.body, offset)?;
    if spki.tag != 0x30 {
        return Err(HookError::InvalidDer(
            "subjectPublicKeyInfo is not SEQUENCE",
        ));
    }
    Ok(spki.raw)
}

/// Computes a FIPS 180-4 SHA-256 digest in pure Rust.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state = SHA256_H0;
    let bit_len = (data.len() as u64).wrapping_mul(8);

    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        compress_sha256_block(&mut state, block);
    }

    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;

    let padded_len = if rem.len() + 1 + 8 <= 64 { 64 } else { 128 };
    tail[padded_len - 8..padded_len].copy_from_slice(&bit_len.to_be_bytes());

    let (tail_blocks, _) = tail[..padded_len].as_chunks::<64>();
    for block in tail_blocks {
        compress_sha256_block(&mut state, block);
    }

    let mut digest = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

/// Encodes bytes using standard RFC 4648 base64 with `=` padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    let out_len = bytes.len().div_ceil(3) * 4;
    let mut out = String::with_capacity(out_len);

    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(BASE64_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(BASE64_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }

    out
}

/// Builds Chromium/Electron proxy and SPKI pin flags in deterministic order, skipping duplicates.
pub fn build_electron_args(mitm_port: u16, spki_pin: &str, existing_args: &[String]) -> Vec<String> {
    let candidates = [
        (
            "--proxy-server=",
            format!("--proxy-server=http://127.0.0.1:{mitm_port}"),
        ),
        (
            "--proxy-bypass-list=",
            "--proxy-bypass-list=127.0.0.1;localhost".to_owned(),
        ),
        (
            "--ignore-certificate-errors-spki-list=",
            format!("--ignore-certificate-errors-spki-list={spki_pin}"),
        ),
    ];

    candidates
        .into_iter()
        .filter(|(prefix, _)| !has_flag_prefix(existing_args, prefix))
        .map(|(_, flag)| flag)
        .collect()
}

fn has_flag_prefix(args: &[String], prefix: &str) -> bool {
    let bare = prefix.trim_end_matches('=');
    args.iter()
        .any(|arg| arg.starts_with(prefix) || arg == bare)
}

fn compress_sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

struct DerTlv<'a> {
    tag: u8,
    raw: &'a [u8],
    body: &'a [u8],
    next: usize,
}

fn read_der_tlv(bytes: &[u8], offset: usize) -> Result<DerTlv<'_>, HookError> {
    let tag = *bytes
        .get(offset)
        .ok_or(HookError::InvalidDer("unexpected end reading tag"))?;
    let len_byte = *bytes
        .get(offset + 1)
        .ok_or(HookError::InvalidDer("unexpected end reading length"))?;

    let (content_len, content_start) = if len_byte < 0x80 {
        (usize::from(len_byte), offset + 2)
    } else if len_byte == 0x80 {
        return Err(HookError::InvalidDer("indefinite DER length not allowed"));
    } else {
        let num_octets = usize::from(len_byte & 0x7f);
        if num_octets > std::mem::size_of::<usize>() {
            return Err(HookError::InvalidDer("DER length exceeds usize"));
        }
        let len_end = offset
            .checked_add(2)
            .and_then(|v| v.checked_add(num_octets))
            .ok_or(HookError::InvalidDer("DER length offset overflow"))?;
        let octets = bytes
            .get(offset + 2..len_end)
            .ok_or(HookError::InvalidDer("truncated DER length octets"))?;
        if octets[0] == 0 {
            return Err(HookError::InvalidDer("non-minimal DER length encoding"));
        }
        let mut len = 0usize;
        for &b in octets {
            len = len
                .checked_shl(8)
                .and_then(|v| v.checked_add(usize::from(b)))
                .ok_or(HookError::InvalidDer("DER length overflow"))?;
        }
        if len < 0x80 {
            return Err(HookError::InvalidDer("non-minimal long-form DER length"));
        }
        (len, len_end)
    };

    let end = content_start
        .checked_add(content_len)
        .ok_or(HookError::InvalidDer("DER element end overflow"))?;
    let raw = bytes
        .get(offset..end)
        .ok_or(HookError::InvalidDer("truncated DER element content"))?;
    let body = &bytes[content_start..end];
    Ok(DerTlv {
        tag,
        raw,
        body,
        next: end,
    })
}

fn render_python_sitecustomize(ca_bundle_path: &Path) -> String {
    let escaped = escape_python_string(&ca_bundle_path.to_string_lossy());
    format!(
        r#"_SUBRUN_CA_PATH = "{escaped}"

if not globals().get("_SUBRUN_PATCHED"):
    _SUBRUN_PATCHED = True
    try:
        import importlib.util
        import os
        import ssl
        import sys

        # Chain-load the first shadowed sitecustomize.py (e.g. Homebrew Python's site-packages setup).
        _this_file = os.path.realpath(__file__)
        _this_dir = os.path.realpath(os.path.dirname(__file__))
        for _entry in list(sys.path):
            if not _entry:
                continue
            try:
                if os.path.realpath(_entry) == _this_dir:
                    continue
                _candidate = os.path.join(_entry, "sitecustomize.py")
                if not os.path.isfile(_candidate) or os.path.realpath(_candidate) == _this_file:
                    continue
            except Exception:
                continue
            try:
                _spec = importlib.util.spec_from_file_location(
                    "_subrun_chained_sitecustomize",
                    _candidate,
                )
                if _spec is not None and _spec.loader is not None:
                    _mod = importlib.util.module_from_spec(_spec)
                    _spec.loader.exec_module(_mod)
            except Exception:
                pass
            break

        _ca_path = _SUBRUN_CA_PATH or os.environ.get("SSL_CERT_FILE")
        if _ca_path and os.path.isfile(_ca_path):
            try:
                import certifi

                certifi.where = lambda _p=_ca_path: _p
                if hasattr(certifi, "core"):
                    certifi.core.where = lambda _p=_ca_path: _p
            except Exception:
                pass

            _orig_create_default_context = ssl.create_default_context

            def _subrun_create_default_context(
                purpose=ssl.Purpose.SERVER_AUTH,
                *,
                cafile=None,
                capath=None,
                cadata=None,
            ):
                if cafile is None and capath is None and cadata is None:
                    cafile = _ca_path
                return _orig_create_default_context(
                    purpose=purpose,
                    cafile=cafile,
                    capath=capath,
                    cadata=cadata,
                )

            ssl.create_default_context = _subrun_create_default_context
    except Exception:
        pass
"#
    )
}

fn escape_python_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_ascii() => out.push(c),
            c if (c as u32) <= 0xffff => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out
}

fn format_node_option_path(path: &str) -> String {
    if !path
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\')
    {
        return path.to_owned();
    }
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for ch in path.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn node_options_has_require(existing: &str, hook_path: &str) -> bool {
    let tokens = tokenize_node_options(existing);
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        if (tok == "--require" || tok == "-r")
            && let Some(next) = tokens.get(i + 1)
        {
            if next == hook_path {
                return true;
            }
            i += 2;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--require=")
            && val == hook_path
        {
            return true;
        }
        i += 1;
    }
    false
}

fn tokenize_node_options(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars();
    let mut quote: Option<char> = None;

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some('"') if ch == '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            Some(_) => current.push(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            None => current.push(ch),
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn write_public_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}
