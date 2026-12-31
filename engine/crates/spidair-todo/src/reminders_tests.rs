use serde_json::json;

use super::*;

fn file() -> (tempfile::TempDir, RemindersFile) {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = RemindersFile::in_dir(dir.path());
    (dir, file)
}

fn add(file: &RemindersFile, text: &str) -> u64 {
    file.change(&Change::Add(text.into())).expect("added").1
}

fn texts(list: &Reminders) -> Vec<&str> {
    list.ordered().into_iter().map(|item| item.text.as_str()).collect()
}

fn call(tool: &RemindersTool, args: Value) -> (bool, String) {
    let out = tool.run(args);
    let text = out
        .content
        .iter()
        .filter_map(|block| match block {
            spidair_types::ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect();
    (out.is_error, text)
}

#[test]
fn a_change_is_kept_in_the_file_and_read_back() {
    let (_dir, file) = file();
    assert_eq!(file.load().expect("no file yet"), Reminders::default());
    let milk = add(&file, "  buy milk \n today ");
    let call_id = add(&file, "call the bank");
    file.change(&Change::SetText {
        id: call_id,
        text: "call the bank at nine".into(),
    })
    .expect("edited");
    file.change(&Change::SetDone { id: milk, done: true }).expect("done");
    let list = file.load().expect("read");
    assert_eq!(
        texts(&list),
        ["call the bank at nine", "buy milk   today"],
        "open first"
    );
    assert_eq!(list.open(), 1);
    assert!(list.get(milk).expect("kept").done_at.is_some());
    file.change(&Change::SetDone { id: milk, done: false }).expect("opened");
    let list = file.load().expect("read");
    assert_eq!(list.open(), 2);
    assert_eq!(list.get(milk).expect("kept").done_at, None);
}

#[test]
fn the_done_ones_are_shown_the_last_checked_first() {
    let mut list = Reminders::default();
    for text in ["a", "b", "c"] {
        list.apply(&Change::Add(text.into()), 1).expect("added");
    }
    list.apply(&Change::SetDone { id: 3, done: true }, 10).expect("done");
    list.apply(&Change::SetDone { id: 1, done: true }, 20).expect("done");
    assert_eq!(texts(&list), ["b", "a", "c"]);
    // Checking a done one again keeps the time it was checked.
    list.apply(&Change::SetDone { id: 3, done: true }, 30).expect("again");
    assert_eq!(texts(&list), ["b", "a", "c"]);
}

#[test]
fn a_removed_id_is_not_used_again() {
    let (_dir, file) = file();
    add(&file, "one");
    let two = add(&file, "two");
    add(&file, "three");
    file.change(&Change::Remove(two)).expect("removed");
    assert_eq!(texts(&file.load().expect("read")), ["one", "three"]);
    file.change(&Change::Remove(3)).expect("removed");
    assert_eq!(add(&file, "four"), 4, "#3 is not handed out again");
}

#[test]
fn a_hand_written_file_without_next_id_gets_free_ids_and_keeps_unknown_fields() {
    let (_dir, file) = file();
    std::fs::write(
        file.path(),
        r#"{"items":[{"id":7,"text":"seven","tag":"home"}],"version":1}"#,
    )
    .expect("write");
    assert_eq!(add(&file, "eight"), 8);
    let written: Value = serde_json::from_str(&std::fs::read_to_string(file.path()).expect("read")).expect("json");
    assert_eq!(written["version"], 1);
    assert_eq!(written["items"][0]["tag"], "home");
}

#[test]
fn a_file_that_is_not_the_list_is_never_written_over() {
    let (_dir, file) = file();
    std::fs::write(file.path(), "my shopping: milk").expect("write");
    let error = file.change(&Change::Add("x".into())).expect_err("refused");
    assert!(error.to_string().contains("left as it is"), "{error}");
    assert_eq!(std::fs::read_to_string(file.path()).expect("read"), "my shopping: milk");
    let (is_error, text) = call(&RemindersTool::new(file), json!({"action": "list"}));
    assert!(is_error, "{text}");
}

#[test]
fn a_text_of_the_longest_length_is_taken() {
    let (_dir, file) = file();
    add(&file, &"x".repeat(MAX_TEXT));
}

#[test]
fn a_refusal_says_what_is_wrong() {
    assert_eq!(Refused::EmptyText.to_string(), "a reminder needs a text");
    assert_eq!(Refused::LongText.to_string(), "a reminder is at most 2000 characters");
    assert_eq!(Refused::Missing(7).to_string(), "there is no reminder #7");
}

#[test]
fn a_file_that_cannot_be_read_is_not_an_empty_list() {
    let (_dir, file) = file();
    std::fs::create_dir(file.path()).expect("a folder in the way");
    let error = file.load().expect_err("not a missing file");
    assert!(matches!(error, FileError::Io { .. }), "{error}");
}

#[test]
fn the_model_is_told_the_tool_and_its_actions() {
    let (_dir, file) = file();
    let def = RemindersTool::new(file).definition();
    assert_eq!(def.name, REMINDERS_TOOL);
    assert!(
        def.description.contains("operator's personal reminders"),
        "{}",
        def.description
    );
    assert_eq!(
        def.parameters["properties"]["action"]["enum"],
        json!(["list", "add", "done", "edit"])
    );
    assert_eq!(def.parameters["required"], json!(["action"]));
}

#[test]
fn ten_done_reminders_are_all_named() {
    let mut list = Reminders::default();
    for n in 1..=10 {
        list.apply(&Change::Add(format!("r{n}")), n).expect("added");
        list.apply(&Change::SetDone { id: n, done: true }, n).expect("done");
    }
    let text = list_text(&list);
    assert!(!text.contains("older done"), "{text}");
    assert_eq!(text.lines().count(), 11);
}

#[test]
fn a_refused_change_leaves_the_file_as_it_was() {
    let (_dir, file) = file();
    add(&file, "keep");
    let before = std::fs::read_to_string(file.path()).expect("read");
    for change in [
        Change::Add("   ".into()),
        Change::Add("x".repeat(MAX_TEXT + 1)),
        Change::Remove(9),
        Change::SetDone { id: 9, done: true },
        Change::SetText {
            id: 1,
            text: "\n".into(),
        },
    ] {
        let error = file.change(&change).expect_err("refused");
        assert!(matches!(error, FileError::Refused(_)), "{change:?}: {error}");
    }
    assert_eq!(std::fs::read_to_string(file.path()).expect("read"), before);
}

#[test]
fn writers_at_the_same_time_lose_nothing() {
    let (_dir, file) = file();
    let writers: Vec<_> = (0..8)
        .map(|w| {
            let file = file.clone();
            std::thread::spawn(move || {
                for n in 0..10 {
                    add(&file, &format!("{w}-{n}"));
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().expect("a writer");
    }
    let list = file.load().expect("read");
    let mut ids: Vec<u64> = list.items.iter().map(|item| item.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 80, "every add kept, every id its own");
}

#[cfg(unix)]
#[test]
fn only_the_owner_reads_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, file) = file();
    add(&file, "secret plan");
    let mode = std::fs::metadata(file.path()).expect("meta").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn the_tool_lists_adds_checks_off_and_edits() {
    let (_dir, file) = file();
    let tool = RemindersTool::new(file.clone());
    assert_eq!(
        call(&tool, json!({"action": "list"})),
        (false, "There are no reminders.".into())
    );
    let (is_error, text) = call(&tool, json!({"action": "add", "text": "buy milk"}));
    assert!(!is_error);
    assert_eq!(text, "Added: [ ] #1 buy milk\n1 open.");
    call(&tool, json!({"action": "add", "text": "water the plants"}));
    let (_, text) = call(&tool, json!({"action": "edit", "id": 2, "text": "water the basil"}));
    assert_eq!(text, "Changed: [ ] #2 water the basil\n2 open.");
    let (_, text) = call(&tool, json!({"action": "done", "id": 1}));
    assert_eq!(text, "Checked off: [x] #1 buy milk\n1 open.");
    let (_, text) = call(&tool, json!({"action": "list"}));
    assert_eq!(
        text,
        "Reminders: 1 open, 1 done.\n[ ] #2 water the basil\n[x] #1 buy milk"
    );
    let (_, text) = call(&tool, json!({"action": "done", "id": 1, "reopen": true}));
    assert_eq!(text, "Opened again: [ ] #1 buy milk\n2 open.");
    for bad in [
        json!({"action": "done"}),
        json!({"action": "done", "id": 40}),
        json!({"action": "add"}),
        json!({"action": "edit", "id": 1}),
        json!({"action": "delete", "id": 1}),
    ] {
        let (is_error, text) = call(&tool, bad.clone());
        assert!(is_error, "{bad}: {text}");
    }
    assert_eq!(file.load().expect("read").open(), 2);
}

#[test]
fn list_counts_the_older_done_ones_instead_of_naming_them() {
    let mut list = Reminders::default();
    for n in 1..=13 {
        list.apply(&Change::Add(format!("r{n}")), n).expect("added");
        list.apply(&Change::SetDone { id: n, done: true }, n).expect("done");
    }
    let text = list_text(&list);
    assert!(text.ends_with("(3 older done ones are not listed)"), "{text}");
    assert_eq!(text.lines().count(), 12);
}

#[test]
fn the_definition_holds_nothing_of_the_list() {
    let (_dir, file) = file();
    let tool = RemindersTool::new(file.clone());
    let before = serde_json::to_string(&tool.definition()).expect("def");
    add(&file, "buy milk");
    let after = serde_json::to_string(&tool.definition()).expect("def");
    assert_eq!(before, after, "a change to the list changes no declared text");
}
