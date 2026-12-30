//! The verification chain on its own: a good signature, a tampered manifest, a tampered archive, and a key that is not
//! the release key.

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use semver::Version;
use spidair_update::ReleaseTrust;
use spidair_update::Sums;
use spidair_update::release_key;

use crate::server::{engine_script, sums_manifest, tar_gz, test_key};

/// A manifest signed by the test key, with the archive it names.
fn signed() -> (String, Vec<u8>, String, String) {
    let key = test_key(7);
    let archive = tar_gz("spidair", engine_script("0.1.1", "deadbeef").as_bytes());
    let manifest = sums_manifest(&[("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz", &archive)]);
    let signature = release_key::sign(&key.seed, manifest.as_bytes()).unwrap();
    (manifest, archive, signature, key.public)
}

#[test]
fn a_signature_from_the_release_key_verifies() {
    let (manifest, _, signature, public) = signed();
    let trust = ReleaseTrust::from_public_key_hex(&public).unwrap();
    trust.verify_sums(manifest.as_bytes(), &signature).unwrap();
    // The hex may be wrapped; it is the same signature.
    let wrapped = format!("{}\n{}\n", &signature[..100], &signature[100..]);
    trust.verify_sums(manifest.as_bytes(), &wrapped).unwrap();
}

#[test]
fn a_tampered_manifest_does_not_verify() {
    let (manifest, _, signature, public) = signed();
    let trust = ReleaseTrust::from_public_key_hex(&public).unwrap();
    let mut tampered = manifest.into_bytes();
    tampered[0] = if tampered[0] == b'0' { b'1' } else { b'0' };
    let error = trust.verify_sums(&tampered, &signature).err().unwrap().to_string();
    assert!(error.contains("not signed by the spidair release key"), "{error}");
}

#[test]
fn a_signature_from_another_key_does_not_verify() {
    let (manifest, _, _, _) = signed();
    let other = test_key(9);
    let signature = release_key::sign(&other.seed, manifest.as_bytes()).unwrap();
    let trust = ReleaseTrust::from_public_key_hex(&test_key(7).public).unwrap();
    let error = trust
        .verify_sums(manifest.as_bytes(), &signature)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("not signed by the spidair release key"), "{error}");
}

#[test]
fn a_tampered_archive_does_not_match_the_signed_manifest() {
    let (manifest, archive, _, _) = signed();
    let sums = Sums::parse(&manifest).unwrap();
    let expected = sums.digest("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz").unwrap();
    let mut tampered = archive.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    assert_ne!(&crate::server::digest(&tampered), expected);
    assert_eq!(&crate::server::digest(&archive), expected);
}

#[test]
fn the_embedded_release_key_is_a_real_ml_dsa_65_key() {
    // It decodes, and it does not verify the test key's signature: the tests cannot sign for the release key.
    let trust = ReleaseTrust::embedded().unwrap();
    let (manifest, _, signature, _) = signed();
    assert!(trust.verify_sums(manifest.as_bytes(), &signature).is_err());
}

#[test]
fn an_unreadable_signature_file_is_refused() {
    let (manifest, _, _, public) = signed();
    let trust = ReleaseTrust::from_public_key_hex(&public).unwrap();
    for bad in ["", "zz", "00"] {
        assert!(trust.verify_sums(manifest.as_bytes(), bad).is_err(), "{bad:?}");
    }
    // The right length, the wrong content: it does not decode as a signature.
    let forged = "00".repeat(3309);
    let error = trust
        .verify_sums(manifest.as_bytes(), &forged)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("signature"), "{error}");
}

#[test]
fn a_version_tag_that_is_not_the_archive_name_is_not_confused() {
    // The manifest names a file the release's asset list does not: `install` refuses instead of guessing.
    let version = Version::new(0, 1, 1);
    let other = format!("spidair-{version}-aarch64-unknown-linux-gnu.tar.gz");
    let archive = tar_gz("spidair", b"binary");
    let manifest = sums_manifest(&[(&other, &archive)]);
    let sums = Sums::parse(&manifest).unwrap();
    assert!(sums.digest("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz").is_none());
}
