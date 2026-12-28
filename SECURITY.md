# Security policy

## Reporting a vulnerability

Report it privately: open the **Security** tab of this repository and choose **Report a vulnerability**. Do not open a
public issue or pull request for a vulnerability.

Include the spidair version (`spidair --version`), the operating system, and the steps that show the problem.

## Supported versions

The latest published release. Fixes ship in a new release; older releases are not patched.

## Verifying a release

Each release has:

- `SHA384SUMS`, the SHA-384 of each archive, signed with the maintainer's ML-DSA-65 key (`SHA384SUMS.mldsa`). The
  signature is the trust root: `spidair update` verifies it before it installs anything.
- GitHub build provenance for each archive and for `SHA384SUMS`. Check it with `gh attestation verify <file> --repo y0c0ms/spidair`.
  These attestations are Sigstore signatures with classical ECDSA (P-256), not post-quantum; the ML-DSA signature is the
  one that stands for the maintainer's release.

The CI and release process is described in `engine/docs/CI.md`.
