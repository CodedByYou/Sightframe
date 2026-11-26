//! Keys, secrets and passwords to put in config files, from the operating
//! system's secure random source (never a seeded or predictable one).

/// `n` random bytes.
pub fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| format!("No secure random source: {e}"))?;
    Ok(buf)
}

/// A random (version 4) GUID, lowercase: `3f2504e0-4f89-41d3-9a0c-0305e82c3301`.
pub fn guid() -> Result<String, String> {
    let mut b = random_bytes(16)?;
    b[6] = (b[6] & 0x0F) | 0x40; // version 4
    b[8] = (b[8] & 0x3F) | 0x80; // RFC 4122 variant
    let h = hex(&b);
    Ok(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

/// `bytes` random bytes as Base64 (32 bytes: an HMAC-SHA256 / JWT signing key).
pub fn base64_secret(bytes: usize) -> Result<String, String> {
    Ok(base64(&random_bytes(bytes)?))
}

/// `bytes` random bytes as uppercase hex.
pub fn hex_key(bytes: usize) -> Result<String, String> {
    Ok(hex(&random_bytes(bytes)?).to_uppercase())
}

/// Characters a generated password uses: letters, digits and symbols that
/// need no quoting or escaping in a connection string, JSON or XML (no
/// `; = ' " \ < > & ,`), and none that look alike (`0 O 1 l I`).
const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGITS: &[u8] = b"23456789";
const SYMBOLS: &[u8] = b"-_.!@#$%^*()[]{}+~";

/// A password of `len` characters (at least 12) with every kind of
/// character, safe to paste into a connection string or config file as is.
pub fn password(len: usize) -> Result<String, String> {
    let len = len.max(12);
    let all: Vec<u8> = [LOWER, UPPER, DIGITS, SYMBOLS].concat();
    loop {
        let raw = random_bytes(len * 2)?;
        // Rejection sampling: no modulo bias.
        let limit = 256 - (256 % all.len());
        let chars: Vec<u8> = raw.iter().filter(|&&b| (b as usize) < limit).map(|&b| all[b as usize % all.len()]).take(len).collect();
        if chars.len() < len {
            continue;
        }
        let has = |set: &[u8]| chars.iter().any(|c| set.contains(c));
        if has(LOWER) && has(UPPER) && has(DIGITS) && has(SYMBOLS) {
            return Ok(String::from_utf8(chars).unwrap_or_default());
        }
    }
}

/// An ASP.NET (.NET Framework) `<machineKey>` for web.config: the same keys
/// on every server of a farm keep forms-authentication cookies and view
/// state valid across them.
pub fn machine_key() -> Result<String, String> {
    Ok(format!(
        r#"<machineKey validationKey="{}" decryptionKey="{}" validation="HMACSHA256" decryption="AES" />"#,
        hex_key(64)?,
        hex_key(32)?
    ))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Standard Base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_and_safety() {
        let g = guid().unwrap();
        assert_eq!(g.len(), 36);
        assert_eq!(&g[14..15], "4", "version 4");
        assert!(matches!(&g[19..20], "8" | "9" | "a" | "b"), "variant");
        assert_ne!(guid().unwrap(), g, "random");
        assert_eq!(base64(b"any carnal pleas"), "YW55IGNhcm5hbCBwbGVhcw==");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64_secret(32).unwrap().len(), 44);
        assert_eq!(hex_key(32).unwrap().len(), 64);
        for _ in 0..50 {
            let p = password(24).unwrap();
            assert_eq!(p.len(), 24);
            assert!(!p.contains([';', '=', '\'', '"', '\\', '<', '>', '&', ',']), "{p}");
            assert!(p.chars().any(|c| c.is_ascii_digit()) && p.chars().any(|c| c.is_ascii_uppercase()));
        }
        let mk = machine_key().unwrap();
        assert!(mk.starts_with("<machineKey validationKey=\"") && mk.contains("validation=\"HMACSHA256\""));
        assert_eq!(mk.split('"').nth(1).unwrap().len(), 128);
        assert_eq!(mk.split('"').nth(3).unwrap().len(), 64);
    }
}
