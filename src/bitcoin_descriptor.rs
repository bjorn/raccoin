use anyhow::{anyhow, bail, Result};
use bitcoin::ScriptBuf;
use std::collections::HashSet;

// BIP 380 input and checksum character sets.
const INPUT_CHARSET: &str = "0123456789()[],'/*abcdefgh@:$%{}IJKLMNOPQRSTUVWXYZ&+-.;<=>?!^_|~ijklmnopqrstuvwxyzABCDEFGH`#\"\\ ";
const CHECKSUM_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn polymod(mut c: u64, val: u64) -> u64 {
    let c0 = c >> 35;
    c = ((c & 0x7_ffff_ffff) << 5) ^ val;
    if c0 & 1 != 0 {
        c ^= 0xf5dee51989;
    }
    if c0 & 2 != 0 {
        c ^= 0xa9fdca3312;
    }
    if c0 & 4 != 0 {
        c ^= 0x1bab10e32d;
    }
    if c0 & 8 != 0 {
        c ^= 0x3706b1677a;
    }
    if c0 & 16 != 0 {
        c ^= 0x644d626ffd;
    }
    c
}

/// Computes the 8-character BIP 380 checksum for a descriptor body (without '#').
pub(crate) fn descriptor_checksum(descriptor: &str) -> Result<String> {
    let mut c: u64 = 1;
    let mut cls: u64 = 0;
    let mut clscount: u64 = 0;

    for ch in descriptor.chars() {
        let pos = INPUT_CHARSET
            .find(ch)
            .ok_or_else(|| anyhow!("invalid character '{}' in descriptor", ch))? as u64;
        c = polymod(c, pos & 31);
        cls = cls * 3 + (pos >> 5);
        clscount += 1;
        if clscount == 3 {
            c = polymod(c, cls);
            cls = 0;
            clscount = 0;
        }
    }
    if clscount > 0 {
        c = polymod(c, cls);
    }
    for _ in 0..8 {
        c = polymod(c, 0);
    }
    c ^= 1;

    let mut out = String::with_capacity(8);
    for j in 0..8 {
        let idx = ((c >> (5 * (7 - j))) & 31) as usize;
        out.push(CHECKSUM_CHARSET[idx] as char);
    }
    Ok(out)
}

/// Strips and validates an optional BIP 380 '#<8-char>' checksum suffix, returning the body.
fn strip_and_verify_checksum(descriptor: &str) -> Result<&str> {
    let mut parts = descriptor.split('#');
    let body = parts.next().unwrap_or("");
    let Some(provided) = parts.next() else {
        return Ok(body);
    };
    if parts.next().is_some() {
        bail!("invalid descriptor '{}': multiple '#' checksum separators", descriptor);
    }
    if provided.len() != 8 {
        bail!(
            "invalid descriptor checksum '{}': expected 8 characters, got {}",
            provided,
            provided.len()
        );
    }
    if !provided
        .bytes()
        .all(|b| CHECKSUM_CHARSET.contains(&b))
    {
        bail!(
            "invalid descriptor checksum '{}': contains characters outside BIP 380 checksum charset",
            provided
        );
    }
    let expected = descriptor_checksum(body)?;
    if provided != expected {
        bail!(
            "descriptor checksum mismatch for '{}': expected '{}', got '{}'",
            body,
            expected,
            provided
        );
    }
    Ok(body)
}

fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    if hex.is_empty() {
        bail!("raw() descriptor script hex must not be empty");
    }
    if !hex.len().is_multiple_of(2) {
        bail!(
            "invalid raw() descriptor hex '{}': odd length ({})",
            hex,
            hex.len()
        );
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let hi = hex_nibble(chunk[0])
            .ok_or_else(|| anyhow!("invalid hex character '{}' in raw() descriptor", chunk[0] as char))?;
        let lo = hex_nibble(chunk[1])
            .ok_or_else(|| anyhow!("invalid hex character '{}' in raw() descriptor", chunk[1] as char))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses a single Bitcoin output descriptor into its output script(s).
///
/// Currently implements BIP 385 top-level `raw(HEX)` descriptors with optional
/// BIP 380 `#CHECKSUM` validation.
pub(crate) fn parse_descriptor_script(descriptor: &str) -> Result<ScriptBuf> {
    let trimmed = descriptor.trim();
    if trimmed.is_empty() {
        bail!("empty Bitcoin output descriptor");
    }

    let body = strip_and_verify_checksum(trimmed)?;

    if let Some(rest) = body.strip_prefix("raw(") {
        let hex = rest
            .strip_suffix(')')
            .ok_or_else(|| anyhow!("malformed raw() descriptor '{}': missing closing ')'", trimmed))?;
        let bytes = decode_hex(hex)?;
        return Ok(ScriptBuf::from_bytes(bytes));
    }

    bail!(
        "unsupported Bitcoin output descriptor '{}': only top-level raw(HEX) is currently supported",
        trimmed
    );
}

/// Parses a list of descriptors into deduplicated `ScriptBuf`s in first-seen order.
pub(crate) fn parse_descriptors(descriptors: &[String]) -> Result<Vec<ScriptBuf>> {
    let mut seen = HashSet::new();
    let mut scripts = Vec::new();
    for descriptor in descriptors {
        let script = parse_descriptor_script(descriptor)?;
        if seen.insert(script.clone()) {
            scripts.push(script);
        }
    }
    Ok(scripts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bip385_raw_official_checksum_vector() {
        // Official BIP 385 / Bitcoin Core test vector
        assert_eq!(descriptor_checksum("raw(deadbeef)").unwrap(), "89f8spxm");
        let script = parse_descriptor_script("raw(deadbeef)#89f8spxm").unwrap();
        assert_eq!(script.as_bytes(), &[0xde, 0xad, 0xbe, 0xef]);
    }

    #[test]
    fn bip385_raw_without_checksum_and_uppercase_hex() {
        let lower = parse_descriptor_script("raw(deadbeef)").unwrap();
        let upper = parse_descriptor_script("raw(DEADBEEF)").unwrap();
        assert_eq!(lower, upper);
        assert_eq!(lower.as_bytes(), &[0xde, 0xad, 0xbe, 0xef]);

        // OP_RETURN single-byte script
        let op_return = parse_descriptor_script("raw(6a)").unwrap();
        assert_eq!(op_return.as_bytes(), &[0x6a]);
    }

    #[test]
    fn bip385_raw_standard_and_nonstandard_scripts() {
        // P2WPKH scriptPubKey
        let p2wpkh =
            parse_descriptor_script("raw(0014751e76e8199196d454941c45d1b3a323f1433bd6)").unwrap();
        assert!(p2wpkh.is_p2wpkh());

        // P2TR scriptPubKey
        let p2tr = parse_descriptor_script(
            "raw(512079be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798)",
        )
        .unwrap();
        assert!(p2tr.is_p2tr());

        // Bare P2PK (no conventional Bitcoin address)
        let p2pk = parse_descriptor_script(
            "raw(210279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798ac)",
        )
        .unwrap();
        assert!(p2pk.is_p2pk());
    }

    #[test]
    fn rejects_invalid_checksums() {
        assert!(parse_descriptor_script("raw(deadbeef)#00000000").is_err());
        assert!(parse_descriptor_script("raw(deadbeef)#89f8spx").is_err());
        assert!(parse_descriptor_script("raw(deadbeef)#89f8spxmm").is_err());
        assert!(parse_descriptor_script("raw(deadbeef)#89f8spx!").is_err());
        assert!(parse_descriptor_script("raw(deadbeef)#89f8spxm#extra").is_err());
    }

    #[test]
    fn rejects_malformed_and_nested_raw_descriptors() {
        assert!(parse_descriptor_script("").is_err());
        assert!(parse_descriptor_script("   ").is_err());
        assert!(parse_descriptor_script("raw()").is_err());
        assert!(parse_descriptor_script("raw(deadbee)").is_err());
        assert!(parse_descriptor_script("raw(zzzz)").is_err());
        assert!(parse_descriptor_script("raw(deadbeef").is_err());
        assert!(parse_descriptor_script("raw(deadbeef))").is_err());
        assert!(parse_descriptor_script("raw(dead beef)").is_err());
        // BIP 385: raw() is top-level only
        assert!(parse_descriptor_script("sh(raw(deadbeef))").is_err());
        assert!(parse_descriptor_script("wsh(raw(deadbeef))").is_err());
    }

    #[test]
    fn deduplicates_identical_scripts() {
        let scripts = parse_descriptors(&[
            "raw(deadbeef)".to_owned(),
            "raw(DEADBEEF)".to_owned(),
            "raw(deadbeef)#89f8spxm".to_owned(),
            "raw(6a)".to_owned(),
        ])
        .unwrap();
        assert_eq!(scripts.len(), 2);
        assert_eq!(scripts[0].as_bytes(), &[0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(scripts[1].as_bytes(), &[0x6a]);
    }
}
