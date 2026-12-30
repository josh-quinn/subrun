/// Maximum reassembled TLS ClientHello handshake message size (including 4-byte header).
pub const MAX_CLIENT_HELLO_BYTES: usize = 16 * 1024;

/// Maximum raw wire bytes buffered while reading TLS ClientHello records.
///
/// Accommodates a full 16 KiB ClientHello plus the 5-byte record header and multi-record overhead.
pub const MAX_CLIENT_HELLO_WIRE_BYTES: usize = 20 * 1024;

const TLS_CONTENT_TYPE_HANDSHAKE: u8 = 0x16;
const TLS_HANDSHAKE_CLIENT_HELLO: u8 = 0x01;
const TLS_EXT_SERVER_NAME: u16 = 0x0000;
const TLS_SNI_HOST_NAME: u8 = 0x00;
const TLS_RECORD_HEADER_LEN: usize = 5;
const TLS_HANDSHAKE_HEADER_LEN: usize = 4;
const MAX_RECORD_PAYLOAD_BYTES: usize = 16_384 + 2_048;
const MAX_SESSION_ID_LEN: usize = 32;
const MAX_DNS_NAME_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;

/// Result of attempting to extract a TLS ClientHello SNI hostname from buffered wire bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SniParseResult {
    Found(String),
    NeedMoreBytes,
    NotTls,
    MissingSni,
    Malformed(&'static str),
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_u16(&mut self) -> Option<u16> {
        let slice = self.read_slice(2)?;
        Some(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn read_slice(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }
}

/// Parses a TLS ClientHello SNI hostname from contiguous raw TLS record bytes (RFC 5246/8446).
///
/// Pure and zero-IO: never consumes or mutates the caller's buffer so the exact prefix bytes can
/// be replayed into a TLS acceptor or raw TCP upstream tunnel.
pub fn parse_client_hello_sni(buf: &[u8]) -> SniParseResult {
    let Some(&first) = buf.first() else {
        return SniParseResult::NeedMoreBytes;
    };
    if first != TLS_CONTENT_TYPE_HANDSHAKE {
        return SniParseResult::NotTls;
    }

    let mut pos = 0usize;
    let mut handshake = Vec::new();
    let mut expected_handshake_len: Option<usize> = None;

    while pos < buf.len() {
        if pos > MAX_CLIENT_HELLO_WIRE_BYTES {
            return SniParseResult::Malformed("ClientHello exceeds max wire size");
        }
        if buf[pos] != TLS_CONTENT_TYPE_HANDSHAKE {
            return SniParseResult::Malformed("non-handshake record inside ClientHello");
        }
        if buf.len() - pos < TLS_RECORD_HEADER_LEN {
            return SniParseResult::NeedMoreBytes;
        }

        let major = buf[pos + 1];
        let minor = buf[pos + 2];
        if major != 0x03 || minor > 0x04 {
            return SniParseResult::Malformed("unsupported TLS record version");
        }

        let record_len = usize::from(u16::from_be_bytes([buf[pos + 3], buf[pos + 4]]));
        if record_len == 0 || record_len > MAX_RECORD_PAYLOAD_BYTES {
            return SniParseResult::Malformed("invalid TLS record length");
        }

        if handshake
            .len()
            .checked_add(record_len)
            .is_none_or(|n| n > MAX_CLIENT_HELLO_BYTES)
        {
            return SniParseResult::Malformed("ClientHello exceeds max handshake size");
        }

        let payload_start = pos + TLS_RECORD_HEADER_LEN;
        let Some(payload_end) = payload_start.checked_add(record_len) else {
            return SniParseResult::Malformed("TLS record length overflow");
        };
        if payload_end > buf.len() {
            return SniParseResult::NeedMoreBytes;
        }

        handshake.extend_from_slice(&buf[payload_start..payload_end]);
        pos = payload_end;

        if expected_handshake_len.is_none() && handshake.len() >= TLS_HANDSHAKE_HEADER_LEN {
            if handshake[0] != TLS_HANDSHAKE_CLIENT_HELLO {
                return SniParseResult::Malformed("expected ClientHello handshake message");
            }
            let body_len = (usize::from(handshake[1]) << 16)
                | (usize::from(handshake[2]) << 8)
                | usize::from(handshake[3]);
            let total_len = match TLS_HANDSHAKE_HEADER_LEN.checked_add(body_len) {
                Some(n) if n <= MAX_CLIENT_HELLO_BYTES => n,
                _ => return SniParseResult::Malformed("ClientHello exceeds max handshake size"),
            };
            expected_handshake_len = Some(total_len);
        }

        if let Some(total_len) = expected_handshake_len
            && handshake.len() >= total_len
        {
            return parse_client_hello_body(&handshake[TLS_HANDSHAKE_HEADER_LEN..total_len]);
        }
    }

    if buf.len() > MAX_CLIENT_HELLO_WIRE_BYTES {
        return SniParseResult::Malformed("ClientHello exceeds max wire size");
    }

    SniParseResult::NeedMoreBytes
}

fn parse_client_hello_body(body: &[u8]) -> SniParseResult {
    let mut cursor = Cursor::new(body);

    // legacy_version (2 bytes) + random (32 bytes)
    if cursor.read_slice(2).is_none() {
        return SniParseResult::Malformed("truncated ClientHello legacy_version");
    }
    if cursor.read_slice(32).is_none() {
        return SniParseResult::Malformed("truncated ClientHello random");
    }

    let Some(session_id_len) = cursor.read_u8() else {
        return SniParseResult::Malformed("truncated ClientHello session_id length");
    };
    if usize::from(session_id_len) > MAX_SESSION_ID_LEN {
        return SniParseResult::Malformed("invalid ClientHello session_id length");
    }
    if cursor.read_slice(usize::from(session_id_len)).is_none() {
        return SniParseResult::Malformed("truncated ClientHello session_id");
    }

    let Some(cipher_suites_len) = cursor.read_u16() else {
        return SniParseResult::Malformed("truncated ClientHello cipher_suites length");
    };
    if cipher_suites_len == 0 || !cipher_suites_len.is_multiple_of(2) {
        return SniParseResult::Malformed("invalid ClientHello cipher_suites length");
    }
    if cursor.read_slice(usize::from(cipher_suites_len)).is_none() {
        return SniParseResult::Malformed("truncated ClientHello cipher_suites");
    }

    let Some(compression_len) = cursor.read_u8() else {
        return SniParseResult::Malformed("truncated ClientHello compression_methods length");
    };
    if compression_len == 0 {
        return SniParseResult::Malformed("empty ClientHello compression_methods");
    }
    if cursor.read_slice(usize::from(compression_len)).is_none() {
        return SniParseResult::Malformed("truncated ClientHello compression_methods");
    }

    if cursor.remaining() == 0 {
        return SniParseResult::MissingSni;
    }

    let Some(extensions_len) = cursor.read_u16() else {
        return SniParseResult::Malformed("truncated ClientHello extensions length");
    };
    let Some(extensions_bytes) = cursor.read_slice(usize::from(extensions_len)) else {
        return SniParseResult::Malformed("truncated ClientHello extensions");
    };
    if cursor.remaining() != 0 {
        return SniParseResult::Malformed("trailing bytes after ClientHello extensions");
    }

    parse_extensions(extensions_bytes)
}

fn parse_extensions(extensions_bytes: &[u8]) -> SniParseResult {
    let mut ext_cursor = Cursor::new(extensions_bytes);
    let mut sni_result: Option<String> = None;
    let mut saw_server_name_ext = false;

    while ext_cursor.remaining() > 0 {
        let Some(ext_type) = ext_cursor.read_u16() else {
            return SniParseResult::Malformed("truncated TLS extension type");
        };
        let Some(ext_len) = ext_cursor.read_u16() else {
            return SniParseResult::Malformed("truncated TLS extension length");
        };
        let Some(ext_data) = ext_cursor.read_slice(usize::from(ext_len)) else {
            return SniParseResult::Malformed("truncated TLS extension body");
        };

        if ext_type == TLS_EXT_SERVER_NAME {
            if saw_server_name_ext {
                return SniParseResult::Malformed("duplicate server_name extension");
            }
            saw_server_name_ext = true;
            match parse_server_name_extension(ext_data) {
                SniParseResult::Found(host) => sni_result = Some(host),
                SniParseResult::MissingSni => {}
                other => return other,
            }
        }
    }

    match sni_result {
        Some(host) => SniParseResult::Found(host),
        None => SniParseResult::MissingSni,
    }
}

fn parse_server_name_extension(ext_data: &[u8]) -> SniParseResult {
    if ext_data.is_empty() {
        return SniParseResult::MissingSni;
    }

    let mut sn_cursor = Cursor::new(ext_data);
    let Some(list_len) = sn_cursor.read_u16() else {
        return SniParseResult::Malformed("truncated server_name list length");
    };
    if list_len == 0 {
        return SniParseResult::MissingSni;
    }
    let Some(list_bytes) = sn_cursor.read_slice(usize::from(list_len)) else {
        return SniParseResult::Malformed("truncated server_name list");
    };
    if sn_cursor.remaining() != 0 {
        return SniParseResult::Malformed("trailing bytes in server_name extension");
    }

    let mut list_cursor = Cursor::new(list_bytes);
    let mut found: Option<String> = None;

    while list_cursor.remaining() > 0 {
        let Some(name_type) = list_cursor.read_u8() else {
            return SniParseResult::Malformed("truncated server_name entry type");
        };
        let Some(name_len) = list_cursor.read_u16() else {
            return SniParseResult::Malformed("truncated server_name entry length");
        };
        let Some(name_bytes) = list_cursor.read_slice(usize::from(name_len)) else {
            return SniParseResult::Malformed("truncated server_name entry bytes");
        };

        if name_type == TLS_SNI_HOST_NAME {
            if found.is_some() {
                return SniParseResult::Malformed("duplicate server_name host_name entry");
            }
            match validate_sni_hostname(name_bytes) {
                Ok(host) => found = Some(host),
                Err(reason) => return SniParseResult::Malformed(reason),
            }
        }
    }

    match found {
        Some(host) => SniParseResult::Found(host),
        None => SniParseResult::MissingSni,
    }
}

fn validate_sni_hostname(raw: &[u8]) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("empty SNI hostname");
    }
    let text = std::str::from_utf8(raw).map_err(|_| "SNI hostname is not valid UTF-8")?;
    if !text.is_ascii() {
        return Err("SNI hostname must be ASCII");
    }
    let trimmed = text.strip_suffix('.').unwrap_or(text);
    if trimmed.is_empty() || trimmed.len() > MAX_DNS_NAME_LEN {
        return Err("invalid SNI hostname length");
    }
    // RFC 6066 section 3 forbids literal IPv4/IPv6 addresses in the SNI host_name field.
    if trimmed.parse::<std::net::IpAddr>().is_ok() {
        return Err("literal IP addresses are not valid SNI hostnames");
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > MAX_DNS_LABEL_LEN {
            return Err("invalid SNI hostname label");
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err("invalid SNI hostname label boundary");
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("invalid character in SNI hostname");
        }
    }
    Ok(trimmed.to_ascii_lowercase())
}
