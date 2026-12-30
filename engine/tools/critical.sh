#!/usr/bin/env bash
# critical.sh: run the critical-path regression suite (docs/engine/design/critical-suite.md) in one command.
# The `critical` nextest profile in engine/.config/nextest.toml selects exactly the tests mapped there: compaction
# (auto and manual), model and provider switch, thinking-level change keeping the prompt cache, resume, /restart,
# subagents (spawn, reply, budget), tool approvals/guard, session saving, and the race tests of those paths.
#   critical.sh [extra cargo nextest args...]
# Local runs on a worker machine are wrapped in the machine's build lock by the caller (as for any workspace test run).
set -euo pipefail
# Tests must never see the engine's own runtime env (a subagent child's depth/run/budget, a restart's hand-over, the
# approval state): run from inside a spidair child they made the subagent_restart_e2e tests see a child and fail.
# Same list as gate.sh.
unset SPIDAIR_SUBAGENT_DEPTH SPIDAIR_SUBAGENT_RUN SPIDAIR_SUBAGENT_BUDGET SPIDAIR_RESTARTED SPIDAIR_RESTART_AGENT SPIDAIR_RESTART_REASON SPIDAIR_RESTART_TO SPIDAIR_RESTART_PREFLIGHT SPIDAIR_APPROVAL_MODE SPIDAIR_APPROVAL_GRANTS
cd "$(dirname "$0")/.."
exec cargo nextest run --profile critical --workspace --locked --no-fail-fast "$@"
