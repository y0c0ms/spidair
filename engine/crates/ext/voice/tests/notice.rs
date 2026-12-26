//! Proof tests of the voice notices (design 4.4, 8.1; VM-06, VM-101, VM-102, VM-103; F17).

use ext_voice::notice::{CONTRACT, Contract, VOICE_OFF};

#[test]
fn vm06_voice_on_sends_one_contract_notice() {
    let mut contract = Contract::new();
    assert_eq!(contract.set_voice(true), Some(CONTRACT));
    assert_eq!(contract.set_voice(true), None, "a second turn-on sends nothing");
    assert_eq!(contract.set_voice(false), Some(VOICE_OFF));
    assert_eq!(contract.set_voice(false), None);
}

#[test]
fn vm101_contract_is_a_notice_with_the_rule() {
    assert!(CONTRACT.contains("SPOKEN:"));
    assert!(CONTRACT.contains("Only the SPOKEN block is read aloud."));
    assert_eq!(VOICE_OFF, "voice is off; answer as text");
}

#[test]
fn vm102_contract_resent_after_compaction() {
    let mut contract = Contract::new();
    assert_eq!(contract.set_voice(true), Some(CONTRACT));
    assert_eq!(contract.next_turn(), None, "in the conversation: nothing due");
    contract.compacted();
    assert_eq!(
        contract.next_turn(),
        Some(CONTRACT),
        "the first turn after the compaction carries it"
    );
    assert_eq!(contract.next_turn(), None);
}

#[test]
fn vm102_compaction_with_voice_off_sends_nothing() {
    let mut contract = Contract::new();
    contract.compacted();
    assert_eq!(contract.next_turn(), None);
}

#[test]
fn f17_model_switch_sends_no_contract_notice() {
    let mut contract = Contract::new();
    assert_eq!(contract.set_voice(true), Some(CONTRACT));
    assert_eq!(contract.model_switched(), None, "the warning stays on screen (VM-103)");
    assert_eq!(
        contract.next_turn(),
        None,
        "the contract is not re-sent by a model switch"
    );
}

#[test]
fn race_resume_with_voice_on_resends_contract_once() {
    let mut contract = Contract::new();
    assert_eq!(contract.set_voice(true), Some(CONTRACT));
    assert_eq!(
        contract.resumed(),
        Some(CONTRACT),
        "after a resume the contract is due (VM-102)"
    );
    assert_eq!(
        contract.next_turn(),
        None,
        "sent once: the contract is in the conversation again"
    );
}
