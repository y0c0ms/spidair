# spidair

Terminal coding harness built on Pi.

## Engine knowledge bundle

Before you change code under `engine/`, read `knowledge/index.md`, then the concept of the crate you change (`knowledge/crates/<crate>.md`).
Update that concept in the same commit as the change, and bump its `verified:` date. `engine/tools/gate.sh fast` runs
`knowledge/tools/okf_lint.py` and `knowledge/tools/coverage_check.py`; a crate concept whose public surface changed after its date is
listed as STALE.
