//! The release signing key: the operations of the offline `spidair-release-key` tool, kept in the library so they are
//! tested with the rest (the tool itself only reads and writes files and never prints the private seed).
//!
//! The private key is the 32-byte ML-DSA seed in hex. It is kept offline; it is never in git, never in the repository's
//! files and never printed.

use ml_dsa::{Keypair, MlDsa65, Seed, Signer, SigningKey};

use crate::error::{Result, UpdateError};
use crate::hex;

/// The length of the private seed in bytes.
pub const SEED_LEN: usize = 32;

/// A new key pair: the private seed in hex, and the public key in hex.
pub fn generate() -> Result<(String, String)> {
    let mut seed = [0u8; SEED_LEN];
    getrandom::fill(&mut seed).map_err(|e| UpdateError::Refused(format!("random: {e}")))?;
    let signing = SigningKey::<MlDsa65>::from_seed(&Seed::from(seed));
    let public = signing.verifying_key().encode();
    Ok((hex::encode(&seed), hex::encode(&public)))
}

/// The public key (hex) of a private seed (hex).
pub fn public_key(seed_hex: &str) -> Result<String> {
    Ok(hex::encode(&signing_key(seed_hex)?.verifying_key().encode()))
}

/// The ML-DSA-65 signature of `message` in hex, made with the private seed (hex).
pub fn sign(seed_hex: &str, message: &[u8]) -> Result<String> {
    let signature = signing_key(seed_hex)?.sign(message);
    Ok(hex::encode(&signature.encode()))
}

fn signing_key(seed_hex: &str) -> Result<SigningKey<MlDsa65>> {
    let bytes = hex::decode(seed_hex).map_err(|e| UpdateError::Refused(format!("private key: {e}")))?;
    let seed: [u8; SEED_LEN] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| UpdateError::Refused(format!("private key: {} bytes, not {SEED_LEN}", bytes.len())))?;
    Ok(SigningKey::<MlDsa65>::from_seed(&Seed::from(seed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_key_signs_what_it_verifies() {
        let (seed, public) = generate().unwrap();
        assert_eq!(seed.len(), SEED_LEN * 2);
        assert_eq!(public.len(), 1952 * 2);
        assert_eq!(public_key(&seed).unwrap(), public);

        let trust = crate::ReleaseTrust::from_public_key_hex(&public).unwrap();
        let signature = sign(&seed, b"hello release").unwrap();
        trust.verify_sums(b"hello release", &signature).unwrap();
        assert!(trust.verify_sums(b"hello releasf", &signature).is_err());
    }

    #[test]
    fn signing_is_deterministic() {
        let (seed, _) = generate().unwrap();
        assert_eq!(sign(&seed, b"same").unwrap(), sign(&seed, b"same").unwrap());
    }

    #[test]
    fn another_key_does_not_verify() {
        let (seed, _) = generate().unwrap();
        let (_, other_public) = generate().unwrap();
        let trust = crate::ReleaseTrust::from_public_key_hex(&other_public).unwrap();
        let signature = sign(&seed, b"hello").unwrap();
        assert!(trust.verify_sums(b"hello", &signature).is_err());
    }

    #[test]
    fn a_malformed_seed_is_refused() {
        assert!(public_key("00").is_err());
        assert!(public_key(&"zz".repeat(SEED_LEN)).is_err());
    }
}
