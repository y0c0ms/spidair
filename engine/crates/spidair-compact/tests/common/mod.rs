//! Replay of recorded compaction points, shared by the gate test (`tests/replay.rs`) and the comparison run
//! (`examples/replay.rs`). See docs/engine/VCC-REPLAY.md.

pub(crate) mod measure;
pub(crate) mod recall;
pub(crate) mod replay;
pub(crate) mod report;
pub(crate) mod session;
