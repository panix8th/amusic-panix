//! Read the P-256 key out of Apple's MusicKit `.p8` file (PKCS#8, PEM).
//!
//! PrivateKeyInfo ::= SEQUENCE { version, AlgorithmIdentifier { ecPublicKey,
//! prime256v1 }, OCTET STRING { ECPrivateKey } } and ECPrivateKey ::= SEQUENCE
//! { 1, OCTET STRING d, [0] parameters OPTIONAL, [1] BIT STRING 04|X|Y }.

use crate::b64;

const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

#[derive(Clone, PartialEq, Eq)]
pub struct EcKey {
    pub d: [u8; 32],
    pub x: [u8; 32],
    pub y: [u8; 32],
}

impl std::fmt::Debug for EcKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EcKey { <private> }")
    }
}

/// One DER element: (tag, content, rest).
fn tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
    let (&tag, rest) = input.split_first().ok_or("truncated key file")?;
    let (&first, rest) = rest.split_first().ok_or("truncated key file")?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 3 || rest.len() < n {
            return Err("bad length in key file".into());
        }
        (rest[..n].iter().fold(0usize, |acc, b| (acc << 8) | *b as usize), &rest[n..])
    };
    if rest.len() < len {
        return Err("truncated key file".into());
    }
    Ok((tag, &rest[..len], &rest[len..]))
}

fn expect<'a>(input: &'a [u8], want: u8, what: &str) -> Result<(&'a [u8], &'a [u8]), String> {
    let (tag, content, rest) = tlv(input)?;
    if tag != want {
        return Err(format!("key file: expected {what}"));
    }
    Ok((content, rest))
}

/// Big-endian integer bytes to exactly 32 bytes.
fn fixed32(bytes: &[u8]) -> Result<[u8; 32], String> {
    let trimmed = match bytes.iter().position(|b| *b != 0) {
        Some(i) => &bytes[i..],
        None => &[][..],
    };
    if trimmed.len() > 32 {
        return Err("key file: value longer than 32 bytes".into());
    }
    let mut out = [0u8; 32];
    out[32 - trimmed.len()..].copy_from_slice(trimmed);
    Ok(out)
}

pub fn parse_der(der: &[u8]) -> Result<EcKey, String> {
    let (info, _) = expect(der, 0x30, "a PKCS#8 SEQUENCE")?;
    let (_version, rest) = expect(info, 0x02, "the version")?;
    let (alg, rest) = expect(rest, 0x30, "the algorithm")?;
    let (oid, alg_rest) = expect(alg, 0x06, "the algorithm OID")?;
    if oid != OID_EC_PUBLIC_KEY {
        return Err("this is not an elliptic-curve key (a MusicKit .p8 is)".into());
    }
    let (curve, _) = expect(alg_rest, 0x06, "the curve OID")?;
    if curve != OID_P256 {
        return Err("the key is not on the P-256 curve".into());
    }
    let (inner, _) = expect(rest, 0x04, "the private key")?;
    let (ec, _) = expect(inner, 0x30, "an ECPrivateKey")?;
    let (_v, ec_rest) = expect(ec, 0x02, "the key version")?;
    let (d, mut ec_rest) = expect(ec_rest, 0x04, "the private scalar")?;
    let d = fixed32(d)?;
    let mut public = None;
    while !ec_rest.is_empty() {
        let (tag, content, rest) = tlv(ec_rest)?;
        if tag == 0xa1 {
            let (bits, _) = expect(content, 0x03, "the public key")?;
            // bits[0] = unused bits (0), then 0x04 | X | Y (uncompressed point)
            if bits.len() == 66 && bits[0] == 0 && bits[1] == 4 {
                let mut x = [0u8; 32];
                let mut y = [0u8; 32];
                x.copy_from_slice(&bits[2..34]);
                y.copy_from_slice(&bits[34..66]);
                public = Some((x, y));
            }
        }
        ec_rest = rest;
    }
    let (x, y) = public.ok_or("the key file has no public key part; create the token with tools\\new-dev-token.ps1")?;
    Ok(EcKey { d, x, y })
}

/// Parse a `-----BEGIN PRIVATE KEY-----` PEM (what Apple's download contains).
pub fn parse_pem(pem: &str) -> Result<EcKey, String> {
    let start = pem.find("-----BEGIN PRIVATE KEY-----").ok_or("not a .p8 key file (no BEGIN PRIVATE KEY line)")?;
    let body = &pem[start + "-----BEGIN PRIVATE KEY-----".len()..];
    let end = body.find("-----END PRIVATE KEY-----").ok_or("the key file is cut off (no END line)")?;
    let der = b64::decode(&body[..end]).ok_or("the key file is not valid base64")?;
    parse_der(&der)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Throwaway key made with: openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256
    // (never used anywhere; the matching values come from `openssl pkey -text`).
    const PEM: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgEw6+CLKXsOjKMo87
6PcTyqrtYuAdGsACjrbTRPCPXyyhRANCAATHwdcOhza1Lm0bAwrBaUtD46CJ6Pum
cUk3WGhLplKbzoX1wPQcpmwzJxWwJL5UUauSc6xFnKT+oPlLrjbcHsZE
-----END PRIVATE KEY-----";

    #[test]
    fn reads_scalar_and_point() {
        let k = parse_pem(PEM).unwrap();
        assert_eq!(k.d[..4], [0x13, 0x0e, 0xbe, 0x08]);
        assert_eq!(k.x[..4], [0xc7, 0xc1, 0xd7, 0x0e]);
        assert_eq!(k.y[28..], [0xdc, 0x1e, 0xc6, 0x44]);
        assert_eq!(format!("{k:?}"), "EcKey { <private> }");
    }

    #[test]
    fn rejects_other_files() {
        assert!(parse_pem("hello").is_err());
        assert!(parse_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----").is_err());
        assert_eq!(fixed32(&[0, 0, 1]).unwrap()[31], 1);
        assert!(fixed32(&[1; 33]).is_err());
    }
}
