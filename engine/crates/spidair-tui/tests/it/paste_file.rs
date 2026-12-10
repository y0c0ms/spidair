//! Behaviour of the paste-file logic: config, block detection, titles, reference lines, file naming and saving.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use spidair_tui::paste_file::{
    ATTACH_OPTION, Block, DEFAULT_MIN_LINES, INLINE_OPTION, PasteFileConfig, attach, attach_title, file_name,
    find_blocks, line_count, reference_line, replace_blocks, save_blocks, stamp_now,
};

fn block(start: usize, text: &str) -> Block {
    Block {
        start,
        end: start + text.len(),
        text: text.to_owned(),
        lines: line_count(text),
    }
}

#[test]
fn constants_match_the_node_reference() {
    assert_eq!(ATTACH_OPTION, "Attach as file (Recommended)");
    assert_eq!(INLINE_OPTION, "Send inline");
    assert_eq!(DEFAULT_MIN_LINES, 25);
}

#[test]
fn config_defaults_for_a_missing_namespace() {
    let defaults = PasteFileConfig {
        enabled: true,
        min_lines: 25,
        ask: true,
    };
    assert_eq!(PasteFileConfig::from_json(&json!({})), defaults);
    assert_eq!(
        PasteFileConfig::from_json(&json!({ "enabled": true, "minLines": 25, "ask": true })),
        defaults
    );
    assert_eq!(PasteFileConfig::default(), defaults);
}

#[test]
fn config_non_object_takes_the_defaults() {
    for raw in [json!(null), json!("10"), json!(false), json!([1, 2])] {
        assert_eq!(PasteFileConfig::from_json(&raw), PasteFileConfig::default(), "{raw}");
    }
}

#[test]
fn config_only_false_turns_enabled_or_ask_off() {
    assert!(!PasteFileConfig::from_json(&json!({ "enabled": false })).enabled);
    assert!(PasteFileConfig::from_json(&json!({ "enabled": "no" })).enabled);
    assert!(!PasteFileConfig::from_json(&json!({ "ask": false })).ask);
    assert!(PasteFileConfig::from_json(&json!({ "ask": 0 })).ask);
}

#[test]
fn config_min_lines_must_be_a_whole_number_of_at_least_one() {
    for bad in [json!(null), json!("10"), json!(0), json!(-3), json!(2.5)] {
        let raw = json!({ "minLines": bad });
        assert_eq!(PasteFileConfig::from_json(&raw).min_lines, 25, "{bad}");
    }
    assert_eq!(PasteFileConfig::from_json(&json!({ "minLines": 40 })).min_lines, 40);
    assert_eq!(PasteFileConfig::from_json(&json!({ "minLines": 10.0 })).min_lines, 10);
    assert_eq!(PasteFileConfig::from_json(&json!({ "minLines": 1 })).min_lines, 1);
}

#[test]
fn line_count_is_split_on_newlines() {
    assert_eq!(line_count(""), 1);
    assert_eq!(line_count("a"), 1);
    assert_eq!(line_count("a\nb\nc"), 3);
    assert_eq!(line_count("a\n"), 2);
}

#[test]
fn a_paste_of_at_least_min_lines_is_a_block_where_it_sits() {
    let big = "a\nb\nc";
    let prompt = "intro\na\nb\nc\noutro";
    assert_eq!(
        find_blocks(prompt, &[big.to_owned()], 3),
        vec![Block {
            start: 6,
            end: 11,
            text: big.to_owned(),
            lines: 3,
        }]
    );
    // exactly min_lines counts, one more does not
    assert_eq!(find_blocks(prompt, &[big.to_owned()], 3).len(), 1);
    assert_eq!(find_blocks(prompt, &[big.to_owned()], 4), Vec::<Block>::new());
}

#[test]
fn the_same_paste_twice_is_found_twice() {
    let big = "x\ny";
    let prompt = format!("{big}\n{big}");
    let blocks = find_blocks(&prompt, &[big.to_owned(), big.to_owned()], 2);
    assert_eq!(blocks.iter().map(|b| b.start).collect::<Vec<_>>(), vec![0, 4]);
}

#[test]
fn an_occurrence_overlapping_a_claimed_block_is_skipped() {
    // "a\na" occurs at 0 and at 2 (overlapping). The first paste claims 0..3, so the occurrence at 2 is skipped
    // and the second paste is not found.
    let paste = "a\na";
    let blocks = find_blocks("a\na\na", &[paste.to_owned(), paste.to_owned()], 2);
    assert_eq!(blocks.iter().map(|b| b.start).collect::<Vec<_>>(), vec![0]);
}

#[test]
fn blocks_come_out_in_prompt_order() {
    let first = "1\n2";
    let second = "3\n4";
    let prompt = format!("{second} and {first}");
    let blocks = find_blocks(&prompt, &[first.to_owned(), second.to_owned()], 2);
    assert_eq!(
        blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
        vec![second, first]
    );
}

#[test]
fn an_empty_paste_is_ignored() {
    assert_eq!(find_blocks("abc", &[String::new()], 1), Vec::<Block>::new());
}

#[test]
fn an_edited_paste_is_not_found() {
    let pasted = "1\n2\n3";
    let prompt = "1\n2\nX";
    assert_eq!(find_blocks(prompt, &[pasted.to_owned()], 3), Vec::<Block>::new());
}

#[test]
fn a_block_starts_at_a_byte_offset_with_multibyte_text_before_it() {
    let big = "é\nü";
    let prompt = format!("héllo {big} end");
    let blocks = find_blocks(&prompt, &[big.to_owned()], 2);
    assert_eq!(blocks.len(), 1);
    assert_eq!(&prompt[blocks[0].start..blocks[0].end], big);
}

#[test]
fn attach_title_counts_lines_and_chars_of_all_blocks() {
    let blocks = vec![block(0, "a\nb\nc"), block(10, "héllo\nwörld")];
    assert_eq!(attach_title(&blocks), "Pasted 5 lines (16 chars). Attach as a file?");
    assert_eq!(attach_title(&[]), "Pasted 0 lines (0 chars). Attach as a file?");
}

#[test]
fn reference_line_has_the_exact_text_with_the_first_line_cut_to_80_chars() {
    let text = format!("{}\nsecond", "z".repeat(100));
    let line = reference_line(&block(0, &text), Path::new("/s/attachments/paste-t-1.txt"));
    assert_eq!(
        line,
        format!(
            "[Pasted text saved to /s/attachments/paste-t-1.txt: 2 lines, {} chars. Read or grep it as needed; first line: \"{}\"]",
            text.chars().count(),
            "z".repeat(80)
        )
    );
}

#[test]
fn reference_line_counts_chars_not_bytes_in_the_first_line() {
    let text = "é".repeat(90);
    let line = reference_line(&block(0, &text), Path::new("/p.txt"));
    assert!(
        line.ends_with(&format!("first line: \"{}\"]", "é".repeat(80))),
        "{line}"
    );
}

#[test]
fn replace_blocks_keeps_the_text_around_each_block() {
    let a = "A\nA";
    let b = "B\nB";
    let prompt = format!("head {a} mid {b} tail");
    let block_a = block(prompt.find(a).expect("a"), a);
    let block_b = block(prompt.find(b).expect("b"), b);
    // given out of prompt order on purpose
    let saved = vec![
        (block_b.clone(), PathBuf::from("/p/2.txt")),
        (block_a.clone(), PathBuf::from("/p/1.txt")),
    ];
    let expected = format!(
        "head {} mid {} tail",
        reference_line(&block_a, Path::new("/p/1.txt")),
        reference_line(&block_b, Path::new("/p/2.txt")),
    );
    assert_eq!(replace_blocks(&prompt, &saved), expected);
}

#[test]
fn replace_blocks_without_blocks_is_the_prompt() {
    assert_eq!(replace_blocks("plain", &[]), "plain");
}

#[test]
fn file_name_is_paste_stamp_n_txt() {
    assert_eq!(
        file_name("2026-11-29T10-02-33-123Z", 3),
        "paste-2026-11-29T10-02-33-123Z-3.txt"
    );
}

#[test]
fn stamp_now_has_the_iso_shape_with_dashes() {
    let stamp = stamp_now();
    let bytes = stamp.as_bytes();
    assert_eq!(bytes.len(), 24, "{stamp}");
    for (i, b) in bytes.iter().enumerate() {
        let expected = match i {
            4 | 7 | 13 | 16 | 19 => b'-',
            10 => b'T',
            23 => b'Z',
            _ => {
                assert!(b.is_ascii_digit(), "{stamp} at {i}");
                continue;
            }
        };
        assert_eq!(*b, expected, "{stamp} at {i}");
    }
}

#[test]
fn save_blocks_writes_exact_content_to_numbered_files_in_block_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("attachments");
    let blocks = vec![block(0, "first\ntext"), block(20, "second\ntext\n")];
    let paths = save_blocks(&target, &blocks).expect("save");
    assert_eq!(paths.len(), 2);
    let stamp = paths[0]
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("paste-"))
        .and_then(|n| n.strip_suffix("-1.txt"))
        .expect("name of block 1")
        .to_owned();
    assert_eq!(paths[0], target.join(file_name(&stamp, 1)));
    assert_eq!(paths[1], target.join(file_name(&stamp, 2)));
    assert_eq!(fs::read_to_string(&paths[0]).expect("read 1"), "first\ntext");
    assert_eq!(fs::read_to_string(&paths[1]).expect("read 2"), "second\ntext\n");
}

#[test]
fn save_blocks_into_a_path_blocked_by_a_regular_file_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let blocker = dir.path().join("attachments");
    fs::write(&blocker, "not a dir").expect("write blocker");
    assert!(save_blocks(&blocker, &[block(0, "a\nb")]).is_err());
}

#[test]
fn attach_fails_when_the_save_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let blocker = dir.path().join("attachments");
    fs::write(&blocker, "not a dir").expect("write blocker");
    let prompt = "a\nb";
    assert!(attach(prompt, &[block(0, prompt)], &blocker).is_err());
}

#[test]
fn attach_saves_and_returns_the_prompt_with_reference_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let big = "p\nq";
    let prompt = format!("before {big} after");
    let blocks = find_blocks(&prompt, &[big.to_owned()], 2);
    let out = attach(&prompt, &blocks, dir.path()).expect("attach");
    let entries: Vec<PathBuf> = fs::read_dir(dir.path())
        .expect("read dir")
        .map(|e| e.expect("entry").path())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(fs::read_to_string(&entries[0]).expect("read"), big);
    assert_eq!(out, format!("before {} after", reference_line(&blocks[0], &entries[0])));
}
