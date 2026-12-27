//! P3 red proof tests of the voice helper (design 5.1, 6.1, 16b; VM-10 to VM-25, F5, F9, F14, F16). The modules here call
//! the P3 surfaces, which are stubs in P3's red state: each call panics, so each test fails at runtime. The rig tests
//! (through the helper binary) are in `tests/rig/p3.rs`.

mod capture;
mod device;
mod endpoint;
mod mode;
mod stt;
mod supervise;
