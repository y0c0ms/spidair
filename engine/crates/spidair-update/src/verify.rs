//! Verification of a release, in the order that matters: the ML-DSA-65 signature over the checksum manifest with the
//! key compiled into this binary, and only then the SHA-384 of the archive against that manifest. Nothing is unpacked
//! before both hold.

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, Verifier, VerifyingKey};
use sha2::{Digest, Sha384};

use crate::error::{Result, UpdateError};
use crate::hex;
use crate::key::RELEASE_PUBLIC_KEY_HEX;

/// The length of a SHA-384 digest.
pub(crate) const SHA384_LEN: usize = 48;

/// The public key a release must be signed with.
///
/// The engine always uses [`ReleaseTrust::embedded`]; the constructor from a key is for the tests, which sign their
/// fixtures with a key of their own (the release private key is not in the repository).
pub struct ReleaseTrust {
    key: VerifyingKey<MlDsa65>,
}

impl ReleaseTrust {
    /// The release key compiled into this binary.
    pub fn embedded() -> Result<Self> {
        Self::from_public_key_hex(RELEASE_PUBLIC_KEY_HEX)
    }

    /// A trust anchor of another key, hex (the release tool prints it).
    pub fn from_public_key_hex(text: &str) -> Result<Self> {
        let bytes = hex::decode(text).map_err(|e| UpdateError::Verify(format!("release public key: {e}")))?;
        let encoded = EncodedVerifyingKey::<MlDsa65>::try_from(bytes.as_slice()).map_err(|_| {
            UpdateError::Verify(format!(
                "release public key: {} bytes is not an ML-DSA-65 key",
                bytes.len()
            ))
        })?;
        Ok(Self {
            key: VerifyingKey::decode(&encoded),
        })
    }

    /// Verifies the hex signature over the exact bytes of the checksum manifest.
    pub fn verify_sums(&self, sums: &[u8], signature_hex: &str) -> Result<()> {
        let bytes = hex::decode(signature_hex)
            .map_err(|e| UpdateError::Verify(format!("signature of {}: {e}", crate::SUMS_ASSET)))?;
        let encoded = EncodedSignature::<MlDsa65>::try_from(bytes.as_slice()).map_err(|_| {
            UpdateError::Verify(format!(
                "signature of the checksums is not an ML-DSA-65 signature ({} bytes)",
                bytes.len()
            ))
        })?;
        let signature = Signature::<MlDsa65>::decode(&encoded)
            .ok_or_else(|| UpdateError::Verify("signature of the checksums does not decode".to_owned()))?;
        self.key
            .verify(sums, &signature)
            .map_err(|_| UpdateError::Verify("the checksums are not signed by the spidair release key".to_owned()))
    }
}

/// The parsed `SHA384SUMS`: one `<hex sha384>  <asset name>` line per artifact (the `sha384sum` format).
#[derive(Debug, Clone, Default)]
pub struct Sums {
    lines: Vec<(String, [u8; SHA384_LEN])>,
}

impl Sums {
    /// Parses the manifest; a line it cannot read is an error, an empty manifest too.
    pub fn parse(text: &str) -> Result<Self> {
        let mut lines = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim_end_matches('\r').trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(digest), Some(name)) = (parts.next(), parts.next()) else {
                return Err(UpdateError::Verify(format!(
                    "SHA384SUMS line {}: not `<digest>  <name>`",
                    number + 1
                )));
            };
            if parts.next().is_some() {
                return Err(UpdateError::Verify(format!(
                    "SHA384SUMS line {}: more than a digest and a name",
                    number + 1
                )));
            }
            let digest = digest_bytes(digest).ok_or_else(|| {
                UpdateError::Verify(format!(
                    "SHA384SUMS line {}: the digest is not 96 hex digits",
                    number + 1
                ))
            })?;
            lines.push((name.trim_start_matches('*').to_owned(), digest));
        }
        if lines.is_empty() {
            return Err(UpdateError::Verify("SHA384SUMS is empty".to_owned()));
        }
        Ok(Self { lines })
    }

    /// The digest of `name`, when the manifest has a line for it.
    pub fn digest(&self, name: &str) -> Option<&[u8; SHA384_LEN]> {
        self.lines
            .iter()
            .find(|(line, _)| line == name)
            .map(|(_, digest)| digest)
    }

    /// The asset names of the manifest, in file order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(|(name, _)| name.as_str())
    }
}

/// The SHA-384 of `bytes`.
pub(crate) fn sha384(bytes: &[u8]) -> [u8; SHA384_LEN] {
    let digest = Sha384::digest(bytes);
    let mut out = [0u8; SHA384_LEN];
    out.copy_from_slice(&digest);
    out
}

fn digest_bytes(text: &str) -> Option<[u8; SHA384_LEN]> {
    let bytes = hex::decode(text).ok()?;
    bytes.as_slice().try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::RELEASE_PUBLIC_KEY_HEX;

    const MANIFEST: &str = "9f1f0e0c0b0a09080706050403020100ffeeddccbbaa99887766554433221100aabbccddeeff00112233445566778899  spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  SHA384SUMS\n";

    #[test]
    fn the_embedded_key_decodes() {
        assert_eq!(RELEASE_PUBLIC_KEY_HEX.len(), 1952 * 2);
        ReleaseTrust::embedded().unwrap();
    }

    #[test]
    fn parses_the_sha384sum_format() {
        let sums = Sums::parse(MANIFEST).unwrap();
        assert_eq!(sums.names().count(), 2);
        assert!(sums.digest("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz").is_some());
        assert!(sums.digest("SHA384SUMS").is_some());
        assert!(sums.digest("nothing.tar.gz").is_none());
        // CRLF and a leading `*` (binary mode) read the same.
        let sums = Sums::parse(&MANIFEST.replace('\n', "\r\n").replace("  spidair", "  *spidair")).unwrap();
        assert!(sums.digest("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz").is_some());
    }

    #[test]
    fn refuses_a_manifest_it_cannot_read() {
        assert!(Sums::parse("").is_err());
        assert!(Sums::parse("abc  file.tar.gz\n").is_err());
        assert!(Sums::parse("a b c\n").is_err());
        assert!(
            Sums::parse(&format!("{}  a.tar.gz b\n", "0".repeat(96))).is_err(),
            "a third column"
        );
        assert!(Sums::parse(&"0".repeat(96)).is_err());
    }

    #[test]
    fn hashes_with_sha384() {
        assert_eq!(
            hex::encode(&sha384(b"")),
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
        );
        assert_eq!(sha384(b"abc").len(), SHA384_LEN);
        assert_ne!(sha384(b"abcd"), sha384(b"abce"));
    }

    #[test]
    fn a_key_of_the_wrong_length_is_refused() {
        let error = ReleaseTrust::from_public_key_hex("00").err().unwrap().to_string();
        assert!(error.contains("release public key"), "{error}");
    }
}
