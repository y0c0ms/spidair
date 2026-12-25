# CI and release

The GitHub workflows live in `.github/workflows/` (ci, nightly, release). This page is the map of them, the release
procedure, and what each part trusts. The one-time repository settings are applied by hand with the commands in the
maintainer's setup note, not by any workflow.

## Workflows

| workflow | when | what | blocking |
|---|---|---|---|
| `ci` | pull request, merge group, push to `main`, and inside `release` | lint (fmt, typos, actionlint); `security` (zizmor and gitleaks on the published tree, `security.yml`, not path-gated); clippy on Linux and on Windows (gnu, cross); `gate.sh full` on Linux (the gate's fmt, clippy, typos, budgets, changelog, tests, doc tests, coverage, deny, audit, machete, tab perf); the whole nextest suite natively on Windows-gnu; the `windows-file-io` nextest group; the golden path and `cache_prefix_stability` on Linux and Windows; `cargo check` on the `rust-version`; `cargo deny`, `cargo doc -D warnings`, `cargo machete` | yes: the `required checks` job names them all |
| `nightly` | 03:17 UTC daily, and by hand | `gate.sh full` on the day's `main`; `cargo audit`; `security` (zizmor, gitleaks); `archive` (`archive.yml`: both archives built and smoke-tested on their own OS, exactly as a release does; creates no release) | no |
| `release` | a `v*` tag, and by hand (dry run) | `ci` on the tag commit; `archive` (`archive.yml`: archives per OS, each smoke-tested on its own OS, `SHA384SUMS`, build provenance); a draft release; the publish job | the draft needs `ci` and every smoke test, so a failed smoke test publishes nothing; the publish job waits for the `release` environment's approval |

Mutation testing (`gate.sh nightly`), Miri, fuzzing and the slow Windows tests are not on Actions: they run on the
maintainer's machines. `ci.yml` is the same file that `release` calls, so a release cannot skip a check.

The required status is one check, `required checks`, which fails when any job it depends on did not succeed (a skipped
job counts as failed). Branch protection names that one check.

## Targets

- Linux: `x86_64-unknown-linux-gnu`, built on `ubuntu-22.04` so the binary needs glibc 2.35 or newer.
- Windows: `x86_64-pc-windows-gnu`, built and tested natively on `windows-2025` with the gnu toolchain.

The Windows target is gnu, not msvc, on purpose: the updater names the Windows asset `x86_64-pc-windows-gnu`
(`engine/crates/spidair-update/src/release.rs`), so an msvc archive would not be the asset that installed copies look
for, and every existing gate (the Windows clippy, the native Windows test runs, the archive name of earlier releases)
tests the gnu triple. Moving to msvc is an engine change plus a new asset name for existing installs; it is not a CI
change.

## Caching

`Swatinem/rust-cache` (built on `actions/cache`) keys the cache on the toolchain and on `Cargo.lock`. Only a push to
`main` saves a cache. Pull requests, fork pull requests, merge groups and release runs restore it and never write one,
so a pull request cannot write a cache that a later run on `main` restores.

## Security of the workflows

- Every action is pinned by its full commit SHA, with the release in a comment. The repository setting
  `sha_pinning_required` makes GitHub refuse any other reference. `dtolnay/rust-toolchain` publishes no tags; its pin is
  the commit of its `stable` branch, which zizmor's pedantic persona reports as a stale reference (the default persona
  does not).
- The default token is read-only (`permissions: {}` at the top of each workflow, `contents: read` per job). The release
  jobs that write are `draft` and `publish` (`contents: write`), plus `id-token` and `attestations` for the provenance.
- No `pull_request_target`. No secret is referenced by any pull-request job. No self-hosted runner.
- Every checkout is `persist-credentials: false`. Each job has a timeout. Concurrency: pull requests cancel their
  superseded run; `main`, merge groups, tags and the release run never cancel.
- The downloaded tools are checked by SHA-256 in the workflow (gitleaks 8.30.1, actionlint 1.7.12). zizmor 1.33.1 is
  installed from PyPI at a pinned version.

## Secret scanning

`security.yml` runs `gitleaks dir --config engine/.gitleaks.toml` on the checkout as published, on every pull request,
push and release run, and nightly. The public repository starts from one snapshot, so the tree is what each run must
keep clean. The full history was scanned once by hand (2026-12-12): no secret; five reviewed hits in the 2026-12-10
snapshot commit, the test lines that the allowlist used to cover by file (see the change record). History is not
scanned on every run: a finding in an old commit would fail every later run.

The allowlist is for test files and recorded fixtures only, each entry naming what it holds. A flagged value in production
code is changed, or, when it is test data, marked on its own line with `gitleaks:allow` and the reason.

## Release procedure

1. Bump `version` in `engine/Cargo.toml` and add the changelog lines. Merge through a pull request to `main`.
2. Dry run: run the `release` workflow by hand on `main`. It builds, smoke-tests and attests both archives and creates
   nothing.
3. Tag the merge commit `vX.Y.Z-rc.N` (a prerelease) or `vX.Y.Z` (stable) and push the tag. The tag must be on `main`
   and match the version; the `version` job refuses anything else. The workflow creates a **draft** release.
4. Download the assets. Check the attestations: `gh attestation verify <file> --repo y0c0ms/spidair`. Check the sums
   with `sha384sum -c SHA384SUMS`.
5. Sign `SHA384SUMS` offline with the release key (kept offline; load its seed from wherever you keep it into
   `SPIDAIR_RELEASE_KEY` for this one command), and check the signature with the key compiled into the tool:

   ```sh
   read -rs SPIDAIR_RELEASE_KEY   # the 32-byte seed, hex, from your offline key store
   export SPIDAIR_RELEASE_KEY
   spidair-release-key sign --key-env SPIDAIR_RELEASE_KEY \
     --in SHA384SUMS --out SHA384SUMS.mldsa
   unset SPIDAIR_RELEASE_KEY
   spidair-release-key verify --in SHA384SUMS --sig SHA384SUMS.mldsa
   gh release upload vX.Y.Z SHA384SUMS.mldsa --repo y0c0ms/spidair
   ```

6. Approve the `publish` job in the `release` environment. It refuses to run unless `SHA384SUMS.mldsa` is on the draft,
   then makes the release public.

The release key never leaves the maintainer's machine and no secret for it exists in GitHub. Rotating it needs a new
engine release (see `docs/engine/UPDATE.md`).

## What each signature proves

- **`SHA384SUMS.mldsa`** (ML-DSA-65, post-quantum) is the trust root: `spidair update` verifies it against the key
  compiled into the binary before it installs anything.
- **Build provenance** (`actions/attest-build-provenance`) records which workflow run built an archive from which commit.
  It is a Sigstore signature with **classical ECDSA (P-256)**, not post-quantum. It helps tell a build from a
  tampered download; it does not replace the ML-DSA signature.

## Rollback

Every release's notes give the rollback: `spidair update --rollback` returns to the previous version.
