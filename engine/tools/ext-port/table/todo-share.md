# TODO share: converter before vs after, all extensions with an index.ts

Before: converter at commit 9217748. After: converter last changed at `f6206fc` (this worktree).

| extension | kind | source lines | before TODO% | after TODO% |
|---|---|---:|---:|---:|
| auto-compact | CORE | 147 | 77.6% | 71.4% |
| auto-verify | EXT | 708 | 89.4% | 78.4% |
| away | EXT | 683 | 88.1% | 75.0% |
| bg-jobs | CORE | 495 | 93.5% | 88.7% |
| boot | CORE | 134 | 79.9% | 79.9% |
| cache-control | CORE | 624 | 91.7% | 76.1% |
| compaction-guard | DROP | 374 | 86.6% | 75.7% |
| control-chars | CORE | 92 | 83.7% | 67.4% |
| discover | EXT | 3621 | 98.2% | 79.2% |
| effort-ladder | EXT | 431 | 92.6% | 72.4% |
| feedback | EXT | 277 | 73.3% | 70.0% |
| gemini-direct | EXT | 408 | 65.4% | 65.4% |
| gemini-search | DROP | 128 | 80.5% | 80.5% |
| herdr | EXT | 414 | 90.8% | 81.9% |
| image-labels | CORE | 278 | 89.2% | 71.6% |
| import-providers | CORE | 92 | 88.0% | 88.0% |
| lazy-tools | CORE | 806 | 90.7% | 77.9% |
| lean-prompt | CORE | 50 | 84.0% | 54.0% |
| loop-guard | EXT | 777 | 93.1% | 67.3% |
| model-discovery | CORE | 162 | 73.5% | 73.5% |
| model-panels | CORE | 1203 | 99.3% | 84.9% |
| mouse-keepalive | DROP | 63 | 68.3% | 68.3% |
| node-guard | EXT | 556 | 86.2% | 72.1% |
| packages | DROP | 294 | 97.3% | 78.9% |
| paste-file | CORE | 241 | 92.9% | 69.3% |
| rich-markdown | DROP | 136 | 83.1% | 77.2% |
| secret-guard | CORE | 1799 | 95.2% | 84.0% |
| skill-inject | CORE | 507 | 95.3% | 80.1% |
| status-line | CORE | 3696 | 95.3% | 79.0% |
| subagents-bridge | DROP | 633 | 90.0% | 78.2% |
| subagents-tree | CORE | 1304 | 95.6% | 91.6% |
| test-scope-guard | CORE | 27 | 29.6% | 29.6% |
| thinking-guard | EXT | 518 | 86.5% | 72.0% |
| todo | CORE | 242 | 91.7% | 78.9% |
| usage | CORE | 486 | 96.1% | 84.4% |
| usage-wait | CORE | 344 | 78.8% | 69.5% |
| view-mode | CORE | 1666 | 90.6% | 72.4% |
| voice | EXT | 1492 | 96.7% | 83.6% |
| workspace-brief | CORE | 542 | 95.8% | 81.4% |
| **total (39)** | | **26450** | **92.6%** (24504/26450) | **78.7%** (20808/26450) |

## Notes

- Extensions: the 39 folders under `extensions/` with an `index.ts`; `_shared` is not an extension. Kind from EXT-TRIAGE.md (`origin/main:docs/engine/EXT-TRIAGE.md`); `n/a` = not in the triage.
- After (v3): `port.mjs` of this converter per extension. TODO = sum of `report.todoByCategory[*].lines` (every `src/*.rs`: lib.rs and the followed modules; equal to `todoLinesAll`). Source = `totalSourceLines` (non-blank lines of index.ts and of every followed relative import, `_shared` included).
- Before (v2): `port.mjs` of the before converter per extension (it writes lib.rs only and follows no import). TODO = the `// TODO(port):` lines of its `src/lib.rs` (every untranslated line it wrote) + the non-blank lines of every file the after run followed (`sourceFileLines`, except index.ts). Each such file is counted as untranslated because v2 did not follow it.
- Before source = non-blank lines of index.ts + the same unfollowed lines, so the before and after denominators are the same set of files (the source column is one number per row; the script checks both).
- Relative imports that neither run follows (outside the extension and `_shared`, `*.test.ts`, not found, npm, `node:` builtins) are in neither numerator nor denominator; they are the `skippedImports` of each report.
- Percent = TODO / source x 100, one decimal. Total = sum of TODO / sum of source over the complete rows only (a row where one run failed is shown with the failure and left out of the total).
- Regenerate: `node engine/tools/ext-port/table/todo-share.mjs --before 9217748` (scratch outputs in `/home/user/build/ext-port/table`).
- Failed conversions: none.
