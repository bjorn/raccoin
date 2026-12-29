use anyhow::{anyhow, bail, Context, Result};
use bitcoin::bip32::{ChildNumber, Xpub};
use bitcoin::secp256k1::Secp256k1;
use bitcoin::{Address, CompressedPublicKey, Network, PublicKey, ScriptBuf};
use std::str::FromStr;

// BIP 380 descriptor checksum
const INPUT_CHARSET: &str = "0123456789()[],'/*abcdefgh@:$%{}IJKLMNOPQRSTUVWXYZ&+-.;<=>?!^_|~ijklmnopqrstuvwxyzABCDEFGH`#\"\\ ";
const CHECKSUM_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GENERATOR: [u64; 5] = [
    0xf5dee51989,
    0xa9fdca3312,
    0x1bab10e32d,
    0x3706b1677a,
    0x644d626ffd,
];

fn polymod(mut chk: u64, value: u64) -> u64 {
    let top = chk >> 35;
    chk = ((chk & 0x7ffffffff) << 5) ^ value;
    for (i, generator) in GENERATOR.iter().enumerate() {
        if (top >> i) & 1 == 1 {
            chk ^= generator;
        }
    }
    chk
}

fn expand(s: &str) -> Option<Vec<u64>> {
    let mut groups = Vec::new();
    let mut symbols = Vec::new();
    for c in s.chars() {
        let v = INPUT_CHARSET.find(c)? as u64;
        symbols.push(v & 31);
        groups.push(v >> 5);
        if groups.len() == 3 {
            symbols.push(groups[0] * 9 + groups[1] * 3 + groups[2]);
            groups.clear();
        }
    }
    match groups.len() {
        1 => symbols.push(groups[0]),
        2 => symbols.push(groups[0] * 3 + groups[1]),
        _ => {}
    }
    Some(symbols)
}

/// Returns the 8 character BIP 380 checksum for a descriptor without checksum.
#[cfg(test)]
fn descriptor_checksum(descriptor: &str) -> Result<String> {
    let mut symbols = expand(descriptor).ok_or_else(|| {
        anyhow!("descriptor contains characters outside the BIP 380 character set")
    })?;
    symbols.extend([0; 8]);
    let mut chk = 1;
    for value in symbols {
        chk = polymod(chk, value);
    }
    let chk = chk ^ 1;
    Ok((0..8)
        .map(|i| CHECKSUM_CHARSET[((chk >> (5 * (7 - i))) & 31) as usize] as char)
        .collect())
}

fn verify_checksum(descriptor: &str, checksum: &str) -> Result<()> {
    if checksum.len() != 8 || !checksum.bytes().all(|b| CHECKSUM_CHARSET.contains(&b)) {
        bail!("invalid descriptor checksum '{}'", checksum);
    }
    let mut symbols = expand(descriptor).ok_or_else(|| {
        anyhow!("descriptor contains characters outside the BIP 380 character set")
    })?;
    symbols.extend(
        checksum
            .bytes()
            .map(|b| CHECKSUM_CHARSET.iter().position(|&c| c == b).unwrap() as u64),
    );
    let mut chk = 1;
    for value in symbols {
        chk = polymod(chk, value);
    }
    if chk != 1 {
        bail!("descriptor checksum '{}' does not match", checksum);
    }
    Ok(())
}

/// Splits off and checks an optional `#CHECKSUM` suffix.
fn strip_checksum(descriptor: &str) -> Result<&str> {
    match descriptor.split_once('#') {
        Some((body, checksum)) => {
            if checksum.contains('#') {
                bail!("descriptor has more than one '#'");
            }
            verify_checksum(body, checksum)?;
            Ok(body)
        }
        None => Ok(descriptor),
    }
}

/// A parsed `combo(KEY)` descriptor (BIP 384).
#[derive(Debug, Clone)]
pub(crate) struct ComboDescriptor {
    key: ComboKey,
}

#[derive(Debug, Clone)]
enum ComboKey {
    /// A single public key.
    Single(PublicKey),
    /// An extended public key with a derivation path and an optional wildcard.
    Extended {
        xpub: Xpub,
        path: Vec<ChildNumber>,
        wildcard: bool,
    },
}

impl ComboDescriptor {
    /// Parses a single top-level `combo(KEY)` descriptor.
    pub(crate) fn parse(descriptor: &str) -> Result<Self> {
        let descriptor = descriptor.trim();
        let body = strip_checksum(descriptor)?;

        let key_expr = body
            .strip_prefix("combo(")
            .and_then(|rest| rest.strip_suffix(')'))
            .ok_or_else(|| anyhow!("'{}' is not a combo(...) descriptor", descriptor))?;

        if key_expr.contains(['(', ')']) {
            bail!("combo() takes a key, not a script expression");
        }
        if key_expr.is_empty() {
            bail!("combo() is missing its key");
        }

        Ok(ComboDescriptor {
            key: parse_key(key_expr)?,
        })
    }

    /// Whether this descriptor ends in a `/*` wildcard and so describes a range of keys.
    pub(crate) fn is_ranged(&self) -> bool {
        matches!(self.key, ComboKey::Extended { wildcard: true, .. })
    }

    /// The scripts for the key at `index`. For descriptors without a wildcard, `index` is ignored.
    pub(crate) fn scripts_at(
        &self,
        secp: &Secp256k1<bitcoin::secp256k1::All>,
        index: u32,
    ) -> Result<Vec<ScriptBuf>> {
        let public_key = match &self.key {
            ComboKey::Single(public_key) => *public_key,
            ComboKey::Extended {
                xpub,
                path,
                wildcard,
            } => {
                let mut path = path.clone();
                if *wildcard {
                    path.push(ChildNumber::from_normal_idx(index)?);
                }
                let derived = xpub.derive_pub(secp, &path)?;
                // Keys derived from an extended key are always serialized compressed.
                PublicKey::new(derived.public_key)
            }
        };
        Ok(combo_scripts(&public_key))
    }
}

/// The scripts a `combo()` key produces: P2PK and P2PKH, plus P2WPKH and
/// P2SH-P2WPKH when the key is compressed.
fn combo_scripts(public_key: &PublicKey) -> Vec<ScriptBuf> {
    let mut scripts = vec![
        ScriptBuf::new_p2pk(public_key),
        ScriptBuf::new_p2pkh(&public_key.pubkey_hash()),
    ];
    if let Ok(compressed) = CompressedPublicKey::try_from(*public_key) {
        scripts.push(ScriptBuf::new_p2wpkh(&compressed.wpubkey_hash()));
        scripts.push(Address::p2shwpkh(&compressed, Network::Bitcoin).script_pubkey());
    }
    scripts
}

fn parse_key(key_expr: &str) -> Result<ComboKey> {
    // Optional key origin information: [fingerprint/path]
    let key_expr = if let Some(rest) = key_expr.strip_prefix('[') {
        let (origin, rest) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("key origin is missing ']'",))?;
        validate_origin(origin)?;
        rest
    } else {
        if key_expr.contains(['[', ']']) {
            bail!("invalid key origin in '{}'", key_expr);
        }
        key_expr
    };

    let mut parts = key_expr.split('/');
    let key = parts.next().unwrap_or_default();
    let steps: Vec<&str> = parts.collect();

    if key.starts_with("xprv") || key.starts_with("tprv") {
        bail!("private extended keys are not supported, use the matching xpub");
    }
    if key.starts_with("ypub")
        || key.starts_with("zpub")
        || key.starts_with("Ypub")
        || key.starts_with("Zpub")
    {
        bail!(
            "only xpub extended keys are supported in descriptors, convert {} first",
            &key[..4]
        );
    }

    if key.starts_with("xpub") {
        let xpub = Xpub::from_str(key).with_context(|| format!("invalid xpub '{}'", key))?;
        let (path, wildcard) = parse_path(&steps)?;
        return Ok(ComboKey::Extended {
            xpub,
            path,
            wildcard,
        });
    }

    if !steps.is_empty() {
        bail!("only extended keys can have a derivation path");
    }

    // Hex public key
    if key.len() == 66 || key.len() == 130 {
        if !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("invalid public key '{}'", key);
        }
        let public_key =
            PublicKey::from_str(key).with_context(|| format!("invalid public key '{}'", key))?;
        return Ok(ComboKey::Single(public_key));
    }

    if bitcoin::PrivateKey::from_wif(key).is_ok() {
        bail!("private keys are not supported, use the public key instead");
    }

    bail!("unsupported key '{}' in combo()", key)
}

fn validate_origin(origin: &str) -> Result<()> {
    let mut parts = origin.split('/');
    let fingerprint = parts.next().unwrap_or_default();
    if fingerprint.len() != 8 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("key origin fingerprint must be 8 hex characters");
    }
    for step in parts {
        parse_child(step).with_context(|| format!("invalid key origin path element '{}'", step))?;
    }
    Ok(())
}

fn parse_child(step: &str) -> Result<ChildNumber> {
    let (digits, hardened) = match step.strip_suffix(['\'', 'h']) {
        Some(digits) => (digits, true),
        None => (step, false),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid derivation index '{}'", step);
    }
    let index: u32 = digits
        .parse()
        .map_err(|_| anyhow!("derivation index '{}' is out of range", step))?;
    if hardened {
        ChildNumber::from_hardened_idx(index)
            .map_err(|_| anyhow!("derivation index '{}' is out of range", step))
    } else {
        ChildNumber::from_normal_idx(index)
            .map_err(|_| anyhow!("derivation index '{}' is out of range", step))
    }
}

/// Parses the derivation steps after an xpub. Returns the fixed path and whether it ends in `/*`.
fn parse_path(steps: &[&str]) -> Result<(Vec<ChildNumber>, bool)> {
    let mut path = Vec::new();
    let mut wildcard = false;
    for (i, step) in steps.iter().enumerate() {
        if *step == "*" {
            if i + 1 != steps.len() {
                bail!("wildcard '*' is only allowed as the last derivation step");
            }
            wildcard = true;
            continue;
        }
        if step.starts_with('*') {
            bail!("hardened wildcards can't be derived from an xpub");
        }
        let child = parse_child(step)?;
        if child.is_hardened() {
            bail!(
                "hardened derivation step '{}' can't be derived from an xpub",
                step
            );
        }
        path.push(child);
    }
    Ok((path, wildcard))
}

/// Parses a whitespace separated list of `combo()` descriptors.
pub(crate) fn parse_combo_descriptors(descriptors: &[String]) -> Result<Vec<ComboDescriptor>> {
    if descriptors.is_empty() {
        bail!("no descriptors given");
    }
    descriptors
        .iter()
        .map(|d| ComboDescriptor::parse(d))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::bip32::Xpriv;
    use bitcoin::hex::DisplayHex;

    fn secp() -> Secp256k1<bitcoin::secp256k1::All> {
        Secp256k1::new()
    }

    fn scripts_hex(descriptor: &str, index: u32) -> Vec<String> {
        ComboDescriptor::parse(descriptor)
            .unwrap()
            .scripts_at(&secp(), index)
            .unwrap()
            .iter()
            .map(|script| script.as_bytes().to_lower_hex_string())
            .collect()
    }

    fn pubkey_from_wif(wif: &str) -> String {
        let private_key = bitcoin::PrivateKey::from_wif(wif).unwrap();
        private_key.public_key(&secp()).to_string()
    }

    fn xpub_from_xprv(xprv: &str) -> String {
        let xprv = Xpriv::from_str(xprv).unwrap();
        Xpub::from_priv(&secp(), &xprv).to_string()
    }

    // BIP 384 test vectors. The published vectors use private keys, so the
    // equivalent public keys are derived here and the expected scripts are
    // the ones listed in the BIP.

    #[test]
    fn bip384_compressed_private_key_vector() {
        let public_key = pubkey_from_wif("L4rK1yDtCWekvXuE6oXD9jCYfFNV2cWRpVuPLBcCU2z8TrisoyY1");
        assert_eq!(
            public_key,
            "03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd"
        );
        assert_eq!(
            scripts_hex(&format!("combo({})", public_key), 0),
            vec![
                "2103a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bdac",
                "76a9149a1c78a507689f6f54b847ad1cef1e614ee23f1e88ac",
                "00149a1c78a507689f6f54b847ad1cef1e614ee23f1e",
                "a91484ab21b1b2fd065d4504ff693d832434b6108d7b87",
            ]
        );
    }

    #[test]
    fn bip384_uncompressed_key_vector() {
        assert_eq!(scripts_hex("combo(04a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd5b8dec5235a0fa8722476c7709c02559e3aa73aa03918ba2d492eea75abea235)", 0), vec![
            "4104a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd5b8dec5235a0fa8722476c7709c02559e3aa73aa03918ba2d492eea75abea235ac",
            "76a914b5bd079c4d57cc7fc28ecf8213a6b791625b818388ac",
        ]);
    }

    #[test]
    fn bip384_xpub_with_origin_vector() {
        assert_eq!(scripts_hex("combo([01234567]xpub6ERApfZwUNrhLCkDtcHTcxd75RbzS1ed54G1LkBUHQVHQKqhMkhgbmJbZRkrgZw4koxb5JaHWkY4ALHY2grBGRjaDMzQLcgJvLJuZZvRcEL)", 0), vec![
            "2102d2b36900396c9282fa14628566582f206a5dd0bcc8d5e892611806cafb0301f0ac",
            "76a91431a507b815593dfc51ffc7245ae7e5aee304246e88ac",
            "001431a507b815593dfc51ffc7245ae7e5aee304246e",
            "a9142aafb926eb247cb18240a7f4c07983ad1f37922687",
        ]);
    }

    #[test]
    fn bip384_ranged_xprv_vector_children() {
        let xpub = xpub_from_xprv("xprvA2JDeKCSNNZky6uBCviVfJSKyQ1mDYahRjijr5idH2WwLsEd4Hsb2Tyh8RfQMuPh7f7RtyzTtdrbdqqsunu5Mm3wDvUAKRHSC34sJ7in334");
        let descriptor = format!("combo({}/*)", xpub);
        assert!(ComboDescriptor::parse(&descriptor).unwrap().is_ranged());

        assert_eq!(
            scripts_hex(&descriptor, 0),
            vec![
                "2102df12b7035bdac8e3bab862a3a83d06ea6b17b6753d52edecba9be46f5d09e076ac",
                "76a914f90e3178ca25f2c808dc76624032d352fdbdfaf288ac",
                "0014f90e3178ca25f2c808dc76624032d352fdbdfaf2",
                "a91408f3ea8c68d4a7585bf9e8bda226723f70e445f087",
            ]
        );
        assert_eq!(
            scripts_hex(&descriptor, 1),
            vec![
                "21032869a233c9adff9a994e4966e5b821fd5bac066da6c3112488dc52383b4a98ecac",
                "76a914a8409d1b6dfb1ed2a3e8aa5e0ef2ff26b15b75b788ac",
                "0014a8409d1b6dfb1ed2a3e8aa5e0ef2ff26b15b75b7",
                "a91473e39884cb71ae4e5ac9739e9225026c99763e6687",
            ]
        );
    }

    #[test]
    fn ranged_descriptor_derives_fixed_path_before_wildcard() {
        let xpub = "xpub6ERApfZwUNrhLCkDtcHTcxd75RbzS1ed54G1LkBUHQVHQKqhMkhgbmJbZRkrgZw4koxb5JaHWkY4ALHY2grBGRjaDMzQLcgJvLJuZZvRcEL";
        // combo(xpub/0/*) child 1 is the same key as combo(xpub/0/1)
        assert_eq!(
            scripts_hex(&format!("combo({}/0/*)", xpub), 1),
            scripts_hex(&format!("combo({}/0/1)", xpub), 0),
        );
        assert!(!ComboDescriptor::parse(&format!("combo({}/0/1)", xpub))
            .unwrap()
            .is_ranged());
    }

    #[test]
    fn bip380_checksum_matches_published_vector() {
        assert_eq!(descriptor_checksum("raw(deadbeef)").unwrap(), "89f8spxm");
    }

    #[test]
    fn accepts_valid_checksum_and_rejects_bad_ones() {
        let key = "03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd";
        let descriptor = format!("combo({})", key);
        let checksum = descriptor_checksum(&descriptor).unwrap();
        assert_eq!(checksum, "jjh3jqzg");

        let with_checksum = format!("{}#{}", descriptor, checksum);
        assert_eq!(scripts_hex(&with_checksum, 0), scripts_hex(&descriptor, 0));

        // Wrong checksum, wrong length, empty, bad character, payload typo, second '#'.
        assert!(ComboDescriptor::parse(&format!("{}#jjh3jqzh", descriptor)).is_err());
        assert!(ComboDescriptor::parse(&format!("{}#jjh3jqz", descriptor)).is_err());
        assert!(ComboDescriptor::parse(&format!("{}#jjh3jqzgg", descriptor)).is_err());
        assert!(ComboDescriptor::parse(&format!("{}#", descriptor)).is_err());
        assert!(ComboDescriptor::parse(&format!("{}#jjh3jqzb", descriptor)).is_err());
        assert!(ComboDescriptor::parse(&format!(
            "combo(03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5be)#{}",
            checksum
        ))
        .is_err());
        assert!(ComboDescriptor::parse(&format!("{}#{}#", descriptor, checksum)).is_err());
    }

    #[test]
    fn rejects_nested_and_malformed_combo_descriptors() {
        let key = "03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd";
        // BIP 384 invalid descriptors
        assert!(ComboDescriptor::parse(&format!("sh(combo({}))", key)).is_err());
        assert!(ComboDescriptor::parse(&format!("wsh(combo({}))", key)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo(pkh({}))", key)).is_err());

        assert!(ComboDescriptor::parse("combo()").is_err());
        assert!(ComboDescriptor::parse(&format!("combo({}", key)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo({})x", key)).is_err());
        assert!(ComboDescriptor::parse(
            "wpkh(03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd)"
        )
        .is_err());
        assert!(ComboDescriptor::parse("combo(03a34b99)").is_err());
        assert!(ComboDescriptor::parse(
            "combo(02ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff)"
        )
        .is_err());
    }

    #[test]
    fn rejects_private_keys_and_unsupported_paths() {
        assert!(ComboDescriptor::parse(
            "combo(L4rK1yDtCWekvXuE6oXD9jCYfFNV2cWRpVuPLBcCU2z8TrisoyY1)"
        )
        .is_err());
        assert!(ComboDescriptor::parse("combo(xprvA2JDeKCSNNZky6uBCviVfJSKyQ1mDYahRjijr5idH2WwLsEd4Hsb2Tyh8RfQMuPh7f7RtyzTtdrbdqqsunu5Mm3wDvUAKRHSC34sJ7in334/*)").is_err());

        let xpub = "xpub6ERApfZwUNrhLCkDtcHTcxd75RbzS1ed54G1LkBUHQVHQKqhMkhgbmJbZRkrgZw4koxb5JaHWkY4ALHY2grBGRjaDMzQLcgJvLJuZZvRcEL";
        assert!(ComboDescriptor::parse(&format!("combo({}/0')", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo({}/*h)", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo({}/*/0)", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo({}/x)", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo({}/2147483648)", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo({}/0/*/*)", xpub)).is_err());
        assert!(ComboDescriptor::parse(
            "combo(03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd/0)"
        )
        .is_err());

        // Bad key origins
        assert!(ComboDescriptor::parse(&format!("combo([0123456]{})", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo([01234567][01234567]{})", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo(01234567]{})", xpub)).is_err());
        assert!(ComboDescriptor::parse(&format!("combo([01234567/0H]{})", xpub)).is_err());
    }

    #[test]
    fn parses_lists_and_rejects_empty_input() {
        let key = "03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd";
        let list = vec![
            format!("combo({})", key),
            format!("combo({})#jjh3jqzg", key),
        ];
        assert_eq!(parse_combo_descriptors(&list).unwrap().len(), 2);
        assert!(parse_combo_descriptors(&[]).is_err());
        assert!(
            parse_combo_descriptors(&[format!("combo({})", key), "nonsense".to_owned()]).is_err()
        );
    }
}
