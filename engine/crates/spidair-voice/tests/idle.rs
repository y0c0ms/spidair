//! Idle cost of voice mode (VM-190, VM-191): the helper process is not started while voice is off.

use spidair_voice::helper_gate::{HelperGate, HelperProcess};

/// A helper process that counts its starts and stops instead of running. It fails its start when `refuse` is set.
#[derive(Debug, Default)]
struct CountingProcess {
    starts: usize,
    stops: usize,
    refuse: bool,
}

impl HelperProcess for CountingProcess {
    fn start(&mut self) -> Result<(), String> {
        if self.refuse {
            return Err("the helper cannot start".into());
        }
        self.starts += 1;
        Ok(())
    }

    fn stop(&mut self) {
        self.stops += 1;
    }
}

#[test]
fn vm190_helper_not_spawned_when_off() {
    let mut gate = HelperGate::new(CountingProcess::default());
    assert!(!gate.running(), "a new gate has voice off and no process");
    gate.set_voice(false).expect("voice off is not a failure");
    assert_eq!(gate.process().starts, 0, "VM-190: voice off starts no helper");
    assert_eq!(gate.process().stops, 0, "VM-190: nothing to stop with voice off");
}

#[test]
fn vm190_helper_starts_once_per_on_and_stops_once_per_off() {
    let mut gate = HelperGate::new(CountingProcess::default());
    gate.set_voice(true).expect("start");
    gate.set_voice(true).expect("already on");
    assert_eq!(gate.process().starts, 1, "voice on starts the helper once");
    gate.set_voice(false).expect("stop");
    gate.set_voice(false).expect("already off");
    assert_eq!(gate.process().stops, 1, "VM-191: voice off stops the helper once");
    assert!(!gate.running(), "VM-191: back to no helper");
}

#[test]
fn vm190_a_refused_start_leaves_voice_off() {
    let mut gate = HelperGate::new(CountingProcess {
        refuse: true,
        ..CountingProcess::default()
    });
    assert!(gate.set_voice(true).is_err(), "a refused start is reported");
    assert!(!gate.running(), "a helper that did not start is not running");
}
