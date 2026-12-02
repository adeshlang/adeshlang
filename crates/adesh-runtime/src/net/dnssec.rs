//! Real Cryptographic DNSSEC Verification (RFC 4034 / RFC 4035 / RFC 6605 / RFC 8080)
//! powered by `ring::signature` and `ring::digest` (zero Tokio).

use ring::{digest, signature};
use std::time::{SystemTime, UNIX_EPOCH};

/// DNSSEC validation result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnssecStatus {
    Secure,
    Insecure,
    Bogus(String),
    Indeterminate,
}

impl DnssecStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Secure => "Secure",
            Self::Insecure => "Insecure",
            Self::Bogus(_) => "Bogus",
            Self::Indeterminate => "Indeterminate",
        }
    }
}

/// DNSKEY record fields (RFC 4034 Section 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnskeyRdata {
    pub flags: u16,
    pub protocol: u8,
    pub algorithm: u8,
    pub public_key: Vec<u8>,
}

impl DnskeyRdata {
    /// Compute the 16-bit DNSKEY key tag per RFC 4034 Appendix B.
    pub fn key_tag(&self) -> u16 {
        let mut wire = Vec::with_capacity(4 + self.public_key.len());
        wire.extend_from_slice(&self.flags.to_be_bytes());
        wire.push(self.protocol);
        wire.push(self.algorithm);
        wire.extend_from_slice(&self.public_key);

        let mut ac: u32 = 0;
        for (i, &b) in wire.iter().enumerate() {
            ac += if (i & 1) == 1 {
                b as u32
            } else {
                (b as u32) << 8
            };
        }
        ac += (ac >> 16) & 0xFFFF;
        (ac & 0xFFFF) as u16
    }

    pub fn is_zone_key(&self) -> bool {
        (self.flags & 0x0100) != 0
    }

    pub fn is_revoked(&self) -> bool {
        (self.flags & 0x0080) != 0
    }

    pub fn is_sep(&self) -> bool {
        (self.flags & 0x0001) != 0
    }
}

/// DS record fields (RFC 4034 Section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsRdata {
    pub key_tag: u16,
    pub algorithm: u8,
    pub digest_type: u8,
    pub digest: Vec<u8>,
}

/// RRSIG record fields (RFC 4034 Section 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RrsigRdata {
    pub type_covered: u16,
    pub algorithm: u8,
    pub labels: u8,
    pub original_ttl: u32,
    pub expiration: u32,
    pub inception: u32,
    pub key_tag: u16,
    pub signer_name: String,
    pub signature: Vec<u8>,
}

/// Canonical RRset item for signature verification.
#[derive(Debug, Clone)]
pub struct CanonicalRr<'a> {
    pub owner: &'a str,
    pub rtype: u16,
    pub rclass: u16,
    pub canonical_rdata: &'a [u8],
}

/// Encode a domain name into canonical lowercase RFC 4034 wire format.
pub fn encode_canonical_name(name: &str) -> Result<Vec<u8>, String> {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return Ok(vec![0]);
    }
    let mut out = Vec::with_capacity(trimmed.len() + 2);
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("invalid DNS label in '{name}'"));
        }
        out.push(label.len() as u8);
        for b in label.bytes() {
            out.push(b.to_ascii_lowercase());
        }
    }
    out.push(0);
    Ok(out)
}

/// Verify a DS record digest against an owner name + DNSKEY (RFC 4034 Section 5.1.4).
pub fn verify_ds_matches_dnskey(
    owner: &str,
    ds: &DsRdata,
    dnskey: &DnskeyRdata,
) -> Result<bool, String> {
    if dnskey.key_tag() != ds.key_tag || dnskey.algorithm != ds.algorithm {
        return Ok(false);
    }
    let mut preimage = encode_canonical_name(owner)?;
    preimage.extend_from_slice(&dnskey.flags.to_be_bytes());
    preimage.push(dnskey.protocol);
    preimage.push(dnskey.algorithm);
    preimage.extend_from_slice(&dnskey.public_key);

    let alg = match ds.digest_type {
        2 => &digest::SHA256,
        4 => &digest::SHA384,
        other => return Err(format!("unsupported DS digest type {other}")),
    };
    let computed = digest::digest(alg, &preimage);
    Ok(computed.as_ref() == ds.digest.as_slice())
}

/// Build the RFC 4034 Section 3.1.8.1 signed data buffer and verify `rrsig`
/// against `dnskey` (optionally checking `now_unix` against inception/expiration).
pub fn verify_rrsig(
    rrsig: &RrsigRdata,
    dnskey: &DnskeyRdata,
    rrset: &[CanonicalRr<'_>],
    now_unix: Option<u32>,
) -> Result<(), String> {
    if dnskey.protocol != 3 {
        return Err(format!("invalid DNSKEY protocol {}", dnskey.protocol));
    }
    if dnskey.is_revoked() {
        return Err("DNSKEY is revoked".to_string());
    }
    if !dnskey.is_zone_key() {
        return Err("DNSKEY does not have ZONE flag set".to_string());
    }
    if dnskey.algorithm != rrsig.algorithm {
        return Err("DNSKEY algorithm mismatch".to_string());
    }
    if dnskey.key_tag() != rrsig.key_tag {
        return Err("DNSKEY key tag mismatch".to_string());
    }
    if rrset.is_empty() {
        return Err("empty RRset".to_string());
    }

    let now = now_unix.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0)
    });
    if now != 0 {
        if serial_gt(rrsig.inception, now) {
            return Err("RRSIG not yet valid (inception in future)".to_string());
        }
        if serial_gt(now, rrsig.expiration) {
            return Err("RRSIG expired".to_string());
        }
    }

    let mut signed_data = Vec::with_capacity(256);
    signed_data.extend_from_slice(&rrsig.type_covered.to_be_bytes());
    signed_data.push(rrsig.algorithm);
    signed_data.push(rrsig.labels);
    signed_data.extend_from_slice(&rrsig.original_ttl.to_be_bytes());
    signed_data.extend_from_slice(&rrsig.expiration.to_be_bytes());
    signed_data.extend_from_slice(&rrsig.inception.to_be_bytes());
    signed_data.extend_from_slice(&rrsig.key_tag.to_be_bytes());
    signed_data.extend_from_slice(&encode_canonical_name(&rrsig.signer_name)?);

    // Canonicalize owner name (handle wildcard label expansion per RFC 4034 §6.2)
    let mut encoded_rrs: Vec<Vec<u8>> = Vec::with_capacity(rrset.len());
    for rr in rrset {
        let owner_wire = canonical_rr_owner(rr.owner, rrsig.labels)?;
        let mut entry = Vec::with_capacity(owner_wire.len() + 10 + rr.canonical_rdata.len());
        entry.extend_from_slice(&owner_wire);
        entry.extend_from_slice(&rr.rtype.to_be_bytes());
        entry.extend_from_slice(&rr.rclass.to_be_bytes());
        entry.extend_from_slice(&rrsig.original_ttl.to_be_bytes());
        entry.extend_from_slice(&(rr.canonical_rdata.len() as u16).to_be_bytes());
        entry.extend_from_slice(rr.canonical_rdata);
        encoded_rrs.push(entry);
    }

    // RFC 4034 §6.3 canonical RR ordering by wire RDATA.
    encoded_rrs.sort();
    for entry in &encoded_rrs {
        signed_data.extend_from_slice(entry);
    }

    verify_raw_signature(
        dnskey.algorithm,
        &dnskey.public_key,
        &signed_data,
        &rrsig.signature,
    )
}

fn canonical_rr_owner(owner: &str, sig_labels: u8) -> Result<Vec<u8>, String> {
    let trimmed = owner.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return Ok(vec![0]);
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() > sig_labels as usize {
        let suffix = &labels[labels.len() - sig_labels as usize..];
        let mut out = vec![1, b'*'];
        for l in suffix {
            out.push(l.len() as u8);
            out.extend(l.bytes().map(|b| b.to_ascii_lowercase()));
        }
        out.push(0);
        Ok(out)
    } else {
        encode_canonical_name(trimmed)
    }
}

/// RFC 1982 serial number greater-than (`a > b`).
fn serial_gt(a: u32, b: u32) -> bool {
    a != b && ((a > b && a - b < (1u32 << 31)) || (a < b && b - a > (1u32 << 31)))
}

fn verify_raw_signature(
    algorithm: u8,
    public_key: &[u8],
    message: &[u8],
    sig: &[u8],
) -> Result<(), String> {
    match algorithm {
        // RSASHA256 (8) & RSASHA512 (10) per RFC 3110 public key wire format.
        8 | 10 => {
            if public_key.len() < 3 {
                return Err("truncated RFC 3110 RSA public key".to_string());
            }
            let (exp_len, offset) = if public_key[0] == 0 {
                if public_key.len() < 3 {
                    return Err("truncated 3-byte RSA exponent length".to_string());
                }
                (
                    u16::from_be_bytes([public_key[1], public_key[2]]) as usize,
                    3usize,
                )
            } else {
                (public_key[0] as usize, 1usize)
            };
            if offset + exp_len >= public_key.len() {
                return Err("malformed RFC 3110 RSA key".to_string());
            }
            let e = &public_key[offset..offset + exp_len];
            let n = &public_key[offset + exp_len..];
            let rsa = signature::RsaPublicKeyComponents { n, e };
            let alg: &'static signature::RsaParameters = if algorithm == 8 {
                &signature::RSA_PKCS1_2048_8192_SHA256
            } else {
                &signature::RSA_PKCS1_2048_8192_SHA512
            };
            rsa.verify(alg, message, sig)
                .map_err(|_| "RSA RRSIG verification failed".to_string())
        }
        // ECDSAP256SHA256 (13): 64-byte X||Y raw key, 64-byte R||S signature.
        13 => {
            if public_key.len() != 64 {
                return Err(format!(
                    "ECDSA P-256 DNSKEY must be 64 bytes, got {}",
                    public_key.len()
                ));
            }
            let mut uncompressed = Vec::with_capacity(65);
            uncompressed.push(0x04);
            uncompressed.extend_from_slice(public_key);
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, uncompressed)
                .verify(message, sig)
                .map_err(|_| "ECDSA P-256 RRSIG verification failed".to_string())
        }
        // ECDSAP384SHA384 (14): 96-byte X||Y raw key, 96-byte R||S signature.
        14 => {
            if public_key.len() != 96 {
                return Err(format!(
                    "ECDSA P-384 DNSKEY must be 96 bytes, got {}",
                    public_key.len()
                ));
            }
            let mut uncompressed = Vec::with_capacity(97);
            uncompressed.push(0x04);
            uncompressed.extend_from_slice(public_key);
            signature::UnparsedPublicKey::new(&signature::ECDSA_P384_SHA384_FIXED, uncompressed)
                .verify(message, sig)
                .map_err(|_| "ECDSA P-384 RRSIG verification failed".to_string())
        }
        // ED25519 (15): 32-byte key, 64-byte signature.
        15 => signature::UnparsedPublicKey::new(&signature::ED25519, public_key)
            .verify(message, sig)
            .map_err(|_| "Ed25519 RRSIG verification failed".to_string()),
        other => Err(format!("unsupported DNSSEC algorithm {other}")),
    }
}

/// Built-in IANA DNSSEC Root Trust Anchors (KSK-2017 tag 20326 + KSK-2024 tag 38696).
pub fn root_trust_anchors() -> Vec<DsRdata> {
    vec![
        DsRdata {
            key_tag: 20326,
            algorithm: 8,
            digest_type: 2,
            digest: hex_decode("E06D44B80B8F1D39A95C0B0D7C65D08458E880409BBC683457104237C7F8EC8D"),
        },
        DsRdata {
            key_tag: 38696,
            algorithm: 8,
            digest_type: 2,
            digest: hex_decode("683D2D0ACB8C9B712A1948B27F741219298D0A450D612C483AF444A4C0FB2B16"),
        },
    ]
}

fn hex_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        if let Ok(b) = u8::from_str_radix(&s[i..i + 2], 16) {
            out.push(b);
        }
        i += 2;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn ed25519_dnssec_rrsig_and_ds_verification() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let dnskey = DnskeyRdata {
            flags: 257, // ZONE + SEP
            protocol: 3,
            algorithm: 15,
            public_key: kp.public_key().as_ref().to_vec(),
        };

        // DS check against owner "example.com"
        let mut preimage = encode_canonical_name("example.com").unwrap();
        preimage.extend_from_slice(&dnskey.flags.to_be_bytes());
        preimage.push(dnskey.protocol);
        preimage.push(dnskey.algorithm);
        preimage.extend_from_slice(&dnskey.public_key);
        let d = digest::digest(&digest::SHA256, &preimage);
        let ds = DsRdata {
            key_tag: dnskey.key_tag(),
            algorithm: 15,
            digest_type: 2,
            digest: d.as_ref().to_vec(),
        };
        assert!(verify_ds_matches_dnskey("example.com", &ds, &dnskey).unwrap());

        // Build RRSIG over an A RRset
        let mut rrsig = RrsigRdata {
            type_covered: 1,
            algorithm: 15,
            labels: 2,
            original_ttl: 300,
            expiration: 2_000_000_000,
            inception: 1_000_000_000,
            key_tag: dnskey.key_tag(),
            signer_name: "example.com".to_string(),
            signature: Vec::new(),
        };
        let rr = CanonicalRr {
            owner: "example.com",
            rtype: 1,
            rclass: 1,
            canonical_rdata: &[93, 184, 216, 34],
        };
        // Recompute signed bytes identically to verify_rrsig
        let mut msg = Vec::new();
        msg.extend_from_slice(&rrsig.type_covered.to_be_bytes());
        msg.push(rrsig.algorithm);
        msg.push(rrsig.labels);
        msg.extend_from_slice(&rrsig.original_ttl.to_be_bytes());
        msg.extend_from_slice(&rrsig.expiration.to_be_bytes());
        msg.extend_from_slice(&rrsig.inception.to_be_bytes());
        msg.extend_from_slice(&rrsig.key_tag.to_be_bytes());
        msg.extend_from_slice(&encode_canonical_name(&rrsig.signer_name).unwrap());
        msg.extend_from_slice(&encode_canonical_name(rr.owner).unwrap());
        msg.extend_from_slice(&rr.rtype.to_be_bytes());
        msg.extend_from_slice(&rr.rclass.to_be_bytes());
        msg.extend_from_slice(&rrsig.original_ttl.to_be_bytes());
        msg.extend_from_slice(&(rr.canonical_rdata.len() as u16).to_be_bytes());
        msg.extend_from_slice(rr.canonical_rdata);
        rrsig.signature = kp.sign(&msg).as_ref().to_vec();

        assert!(
            verify_rrsig(
                &rrsig,
                &dnskey,
                std::slice::from_ref(&rr),
                Some(1_500_000_000)
            )
            .is_ok()
        );
        // Tampered RDATA fails
        let tampered = CanonicalRr {
            owner: "example.com",
            rtype: 1,
            rclass: 1,
            canonical_rdata: &[127, 0, 0, 1],
        };
        assert!(verify_rrsig(&rrsig, &dnskey, &[tampered], Some(1_500_000_000)).is_err());
    }
}
