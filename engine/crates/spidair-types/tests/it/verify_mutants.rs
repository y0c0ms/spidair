//! Behaviour tests that kill mutants `cargo mutants -p spidair-types` missed (ids, timestamps, user content,
//! the stream accumulator, cost sums and the JS number boundary).

use std::collections::HashSet;

use serde_json::json;
use spidair_types::ids::{iso_timestamp, new_uuid_v4, parse_iso_timestamp, uuid_v7_at};
use spidair_types::{AssistantAccumulator, AssistantEvent, ContentBlock, Cost, UserContent};

#[test]
fn uuid_v7_version_and_variant_bits_keep_the_random_bits() {
    let ids: Vec<String> = (0..64).map(|_| uuid_v7_at(0x01a2_043a_14e6)).collect();
    for id in &ids {
        assert_eq!(&id[14..15], "7", "version nibble is always 7: {id}");
        assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'), "{id}");
    }
    // the variant byte keeps 6 random bits: over 64 ids both of its nibbles vary
    let variant: HashSet<&str> = ids.iter().map(|id| &id[19..20]).collect();
    let after: HashSet<&str> = ids.iter().map(|id| &id[20..21]).collect();
    assert!(variant.len() > 1 && after.len() > 1, "{variant:?} {after:?}");
    // so does the low nibble of the version byte
    let low: HashSet<&str> = ids.iter().map(|id| &id[15..16]).collect();
    assert!(low.len() > 1, "{low:?}");
    let v4: Vec<String> = (0..64).map(|_| new_uuid_v4()).collect();
    for id in &v4 {
        assert_eq!(&id[14..15], "4", "{id}");
        assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'), "{id}");
    }
}

#[test]
fn every_day_of_two_400_year_eras_round_trips() {
    // 1970 .. 2770: covers every century and leap rule (2000-02-29, 2100-02-28, 2400-02-29)
    let mut prev = String::new();
    for day in 0..2 * 146_097_u64 {
        let ms = day * 86_400_000 + 3_723_004;
        let iso = iso_timestamp(ms);
        assert_eq!(parse_iso_timestamp(&iso), Some(ms), "{iso}");
        assert!(iso > prev, "dates increase: {prev} -> {iso}");
        assert!(iso.ends_with("T01:02:03.004Z"), "{iso}");
        prev = iso;
    }
    assert_eq!(iso_timestamp(4_107_542_400_000), "2100-03-01T00:00:00.000Z");
    assert_eq!(iso_timestamp(4_107_456_000_000), "2100-02-28T00:00:00.000Z");
}

#[test]
fn time_field_limits_are_inclusive() {
    let ok = [
        ("2026-01-01T23:00:00Z", 1_767_308_400_000),
        ("2026-01-01T00:59:00Z", 1_767_229_140_000),
        ("2026-01-01T00:00:59Z", 1_767_225_659_000),
        ("2026-01-01T00:00:60Z", 1_767_225_660_000),
    ];
    for (s, ms) in ok {
        assert_eq!(parse_iso_timestamp(s), Some(ms), "{s}");
    }
    for bad in ["2026-01-01T00:60:00Z", "2026-01-01T00:00:61Z", "2026-01-01T00:61:00Z"] {
        assert_eq!(parse_iso_timestamp(bad), None, "{bad}");
    }
}

#[test]
fn user_content_from_string_and_blocks() {
    assert_eq!(UserContent::from(String::from("hi")), UserContent::Text("hi".into()));
    let blocks = vec![ContentBlock::text("a"), ContentBlock::text("b")];
    let content = UserContent::from(blocks.clone());
    assert_eq!(content, UserContent::Blocks(blocks));
    assert_eq!(content.text(), "a\nb");
}

#[test]
fn concurrent_tool_calls_keep_their_partial_arguments() {
    let mut acc = AssistantAccumulator::default();
    let start = |i: usize, id: &str| AssistantEvent::ToolCallStart {
        content_index: i,
        id: id.into(),
        name: "read".into(),
    };
    let delta = |i: usize, d: &str| AssistantEvent::ToolCallDelta {
        content_index: i,
        delta: d.into(),
    };
    acc.apply(&start(0, "a"));
    acc.apply(&delta(0, "{\"x\":"));
    acc.apply(&start(1, "b"));
    acc.apply(&delta(1, "{}"));
    acc.apply(&delta(0, "1}"));
    assert_eq!(acc.partial_tool_arguments(0), Some("{\"x\":1}"));
    assert_eq!(acc.partial_tool_arguments(1), Some("{}"));
    acc.apply(&start(0, "a2"));
    assert_eq!(acc.partial_tool_arguments(0), Some(""), "a restarted call starts empty");
    assert_eq!(acc.partial_tool_arguments(1), Some("{}"));
}

#[test]
fn cost_add_sums_each_price() {
    let mut a = Cost {
        input: 1.0,
        output: 2.0,
        cache_read: 3.0,
        cache_write: 4.0,
        total: 10.0,
        total_from_provider: None,
    };
    a.add(&Cost {
        input: 0.5,
        output: 0.25,
        cache_read: 0.125,
        cache_write: 2.0,
        total: 2.875,
        total_from_provider: None,
    });
    let v = serde_json::to_value(&a).unwrap();
    assert_eq!(
        v,
        json!({"input": 1.5, "output": 2.25, "cacheRead": 3.125, "cacheWrite": 6, "total": 12.875})
    );
}

#[test]
fn whole_numbers_are_integers_below_2_pow_53_only() {
    let below = Cost {
        input: 9_007_199_254_740_991.0,
        ..Cost::default()
    };
    assert!(
        serde_json::to_string(&below)
            .unwrap()
            .contains("\"input\":9007199254740991,")
    );
    // the documented boundary: from 2^53 on, whole numbers are written as floats
    let at = Cost {
        input: 9_007_199_254_740_992.0,
        ..Cost::default()
    };
    assert!(
        serde_json::to_string(&at)
            .unwrap()
            .contains("\"input\":9007199254740992.0,")
    );
}
