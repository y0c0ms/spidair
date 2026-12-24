# TODO lines per category: EXT extensions

After run (converter `f6206fc`), the 11 EXT extensions of EXT-TRIAGE.md that converted: auto-verify, away, discover, effort-ladder, feedback, gemini-direct, herdr, loop-guard, node-guard, thinking-guard, voice.

| category | TODO lines | share | EXT extensions with at least one line |
|---|---:|---:|---:|
| regex-string | 2099 | 27.7% | 10 |
| other | 1592 | 21.0% | 11 |
| node-fs-path-os | 1442 | 19.0% | 11 |
| timers | 473 | 6.2% | 6 |
| control-flow | 428 | 5.6% | 8 |
| child-process | 348 | 4.6% | 5 |
| json-config | 291 | 3.8% | 10 |
| closure-state | 250 | 3.3% | 10 |
| ctx-api | 202 | 2.7% | 6 |
| npm-packages | 187 | 2.5% | 9 |
| async-promise | 131 | 1.7% | 4 |
| pi-events-bus | 105 | 1.4% | 3 |
| dynamic-import | 20 | 0.3% | 1 |
| pi-api | 14 | 0.2% | 1 |
| untyped-any | 8 | 0.1% | 1 |
| **total** | **7590** | **100%** | |

## Notes

- Numerator: every `// TODO(port):` placeholder of every `src/*.rs` of the after run (todoByCategory, all followed files), summed over the EXT extensions.
- Share = category lines / total EXT lines. Sorted by lines descending, ties by category name ascending. Categories with no EXT line are left out.
- The category slugs are the sections of docs/engine/EXT-PORTING.md (section 2 lists the same categories for all 39 extensions).
