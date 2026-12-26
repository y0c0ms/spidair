//! P5 red proof tests of the voice helper (design 5.5; VM-55). The module calls the gate, which is a stub in P5's red
//! state: the calls return the wrong values, so the test fails at runtime. The rig tests (through the helper binary) are in
//! `tests/rig/barge.rs`; the sink keep-alive (VM-58) is a unit test in `src/rig/session.rs`.

mod gate;
