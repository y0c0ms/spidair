//! The poison corpus: one content class per known way the API refuses a request, put into a session's history. For each class
//! the engine must answer the next prompt, in the same process and in a resumed one. A class the engine repairs records the
//! repair in the session (a `repair` entry), and the resumed run needs no repair. The mock (`MockAnthropic`) refuses what the
//! API refuses (`request_shape`); the engine runs as the binary, as a user runs it.
//!
//! A class that the request builder already keeps valid (a stored image over the limits is scaled at send time, two system
//! turns and orphan results are normalised) is a regression case: it must answer without a refusal.

#![allow(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use serde_json::{Value, json};
use spidair_session::Session;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{
    AssistantMessage, ContentBlock, Message, StopReason, SystemMessage, ThinkingContent, ToolCall, ToolResultMessage,
    UserContent, UserMessage,
};
use tokio::process::Command;

use crate::support::IsolateState;

/// The model the corpus talks to (the mock answers as Anthropic's Messages API).
const MODEL: &str = "claude-opus-5-5";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// A `w x h` PNG, base64.
fn png(w: u32, h: u32, shade: u8) -> String {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([shade, 60, 200])))
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    STANDARD.encode(out)
}

/// A PNG of incompressible pixels, large enough that its base64 is over the 5 MB limit.
fn noisy_png(side: u32) -> String {
    let mut seed: u32 = 0x9e37_79b9;
    let mut pixels = RgbImage::new(side, side);
    for p in pixels.pixels_mut() {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [low, mid, high, _] = seed.to_le_bytes();
        *p = Rgb([high, mid, low]);
    }
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(pixels)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    STANDARD.encode(out)
}

fn image(data: &str, mime: &str) -> ContentBlock {
    ContentBlock::image(data.to_owned(), mime)
}

fn user(content: impl Into<UserContent>) -> Message {
    Message::User(UserMessage::new(content))
}

/// An assistant message of the corpus's model (its api and provider match the request, so its thinking is sent back).
fn reply(content: Vec<ContentBlock>) -> Message {
    Message::Assistant(AssistantMessage {
        content,
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        model: MODEL.into(),
        stop_reason: StopReason::Stop,
        timestamp: 1,
        ..AssistantMessage::default()
    })
}

fn tool_call(id: &str) -> Message {
    reply(vec![ContentBlock::ToolCall(ToolCall::new(
        id,
        "read",
        json!({"path": "a"}),
    ))])
}

fn tool_result(id: &str, content: Vec<ContentBlock>) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: "read".into(),
        content,
        timestamp: 1,
        ..ToolResultMessage::default()
    })
}

/// The turns of the poisoned history of one class (each ends with an assistant turn, so the next prompt is a user turn).
type Turns = fn() -> Vec<Message>;

/// A tool exchange whose result holds `blocks`: a prompt, the call, the result, and the answer.
fn tool_exchange(blocks: Vec<ContentBlock>) -> Vec<Message> {
    let mut turns = Vec::new();
    turns.extend([
        user("read the file"),
        tool_call("toolu_poison"),
        tool_result("toolu_poison", blocks),
        reply(vec![ContentBlock::text("seen")]),
    ]);
    turns
}

fn oversized_image() -> Vec<Message> {
    vec![
        user(vec![
            ContentBlock::text("the screenshot"),
            image(&png(8001, 2, 10), "image/png"),
        ]),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn many_images() -> Vec<Message> {
    let mut blocks = vec![ContentBlock::text("the screenshots")];
    blocks.extend((0..20).map(|i| image(&png(64, 64, i), "image/png")));
    blocks.push(image(&png(2500, 64, 99), "image/png"));
    vec![user(blocks), reply(vec![ContentBlock::text("seen")])]
}

fn image_over_5mb() -> Vec<Message> {
    vec![
        user(vec![
            ContentBlock::text("the photo"),
            image(&noisy_png(1800), "image/png"),
        ]),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn invalid_base64() -> Vec<Message> {
    vec![
        user(vec![
            ContentBlock::text("the picture"),
            image("!!not base64!!", "image/png"),
        ]),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn wrong_media_type() -> Vec<Message> {
    vec![
        user(vec![
            ContentBlock::text("the picture"),
            image(&png(16, 16, 40), "image/jpeg"),
        ]),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn corrupt_png() -> Vec<Message> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(b"this is not the rest of a png");
    vec![
        user(vec![
            ContentBlock::text("the picture"),
            image(&STANDARD.encode(bytes), "image/png"),
        ]),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn empty_text() -> Vec<Message> {
    tool_exchange(vec![ContentBlock::text(""), image(&png(16, 16, 40), "image/png")])
}

fn whitespace_text() -> Vec<Message> {
    tool_exchange(vec![ContentBlock::text("   \n "), image(&png(16, 16, 40), "image/png")])
}

fn two_system_turns() -> Vec<Message> {
    let system = |text: &str| {
        Message::System(SystemMessage {
            content: UserContent::Text(text.into()),
            timestamp: 1,
            ..SystemMessage::default()
        })
    };
    vec![
        system("imported section one"),
        system("imported section two"),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn orphan_tool_result() -> Vec<Message> {
    vec![
        user("a late result"),
        tool_result("toolu_nobody_called", vec![ContentBlock::text("output")]),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

fn tool_use_without_result() -> Vec<Message> {
    vec![user("run it"), tool_call("toolu_unanswered")]
}

fn thinking_bad_signature() -> Vec<Message> {
    let thinking = ContentBlock::Thinking(ThinkingContent {
        thinking: "weighing the options".into(),
        thinking_signature: Some("forged-from-another-conversation".into()),
        redacted: None,
    });
    vec![
        user("think about it"),
        reply(vec![thinking, ContentBlock::text("done")]),
    ]
}

fn tool_result_over_size() -> Vec<Message> {
    let big = "x".repeat(1_048_577);
    tool_exchange(vec![ContentBlock::text(big)])
}

fn unknown_with_index() -> Vec<Message> {
    vec![
        user("a note with a bell \u{7} in it"),
        reply(vec![ContentBlock::text("seen")]),
    ]
}

/// How the engine heals a class: `Prevented` when the request builder already keeps it valid (the API never refuses it),
/// or `Step { step, refusals }`, the ladder step that heals it (`engine/crates/spidair-agent/src/heal.rs`), after the
/// given number of refusals of the request.
#[derive(Clone, Copy, Debug)]
enum Heal {
    Prevented,
    Step { step: u8, refusals: usize },
}

/// One class of the corpus: its name, the history it poisons, the prompt the first run sends, and how it heals.
struct Class {
    name: &'static str,
    turns: Turns,
    prompt: &'static str,
    heal: Heal,
}

const PROMPT: &str = "the first prompt";

const fn step(step: u8) -> Heal {
    Heal::Step { step, refusals: 1 }
}

/// The classes of the corpus. Those with a `prompt` of their own carry the poison in the prompt (the last turn).
const CORPUS: &[Class] = &[
    Class {
        name: "oversized_image_8001px",
        turns: oversized_image,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "many_images_2500px",
        turns: many_images,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "image_over_5mb",
        turns: image_over_5mb,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "invalid_base64_image",
        turns: invalid_base64,
        prompt: PROMPT,
        heal: step(1),
    },
    Class {
        name: "wrong_media_type",
        turns: wrong_media_type,
        prompt: PROMPT,
        heal: step(1),
    },
    Class {
        name: "corrupt_png_bytes",
        turns: corrupt_png,
        prompt: PROMPT,
        heal: step(1),
    },
    Class {
        name: "empty_text_block",
        turns: empty_text,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "whitespace_text_block",
        turns: whitespace_text,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "two_system_turns",
        turns: two_system_turns,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "orphan_tool_result",
        turns: orphan_tool_result,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "tool_use_without_result",
        turns: tool_use_without_result,
        prompt: PROMPT,
        heal: Heal::Prevented,
    },
    Class {
        name: "thinking_bad_signature",
        turns: thinking_bad_signature,
        prompt: PROMPT,
        heal: step(1),
    },
    Class {
        name: "tool_result_over_size_limit",
        turns: tool_result_over_size,
        prompt: PROMPT,
        heal: step(1),
    },
    Class {
        name: "unknown_rejection_with_index",
        turns: unknown_with_index,
        prompt: PROMPT,
        heal: step(1),
    },
    // Unnamed refusals: no index names the block. Step 2 strips a control character from the history.
    Class {
        name: "unnamed_control_char_previous_turn",
        turns: previous_control,
        prompt: PROMPT,
        heal: step(2),
    },
    Class {
        name: "unnamed_control_char_deep",
        turns: unnamed_control_deep,
        prompt: PROMPT,
        heal: step(2),
    },
    // Step 3 notes the turn before the new prompt, which holds the marker here.
    Class {
        name: "unnamed_marker_previous_turn",
        turns: previous_marker,
        prompt: PROMPT,
        heal: step(3),
    },
    // Plain text that step 2 cannot strip, deep in history: the previous turn is noted and refused again; step 4 heals it.
    Class {
        name: "unnamed_marker_deep",
        turns: unnamed_marker_deep,
        prompt: PROMPT,
        heal: Heal::Step { step: 4, refusals: 2 },
    },
    // Named twice: located repair fixes the first marker, the second is named again, and only the local summary heals it.
    Class {
        name: "named_refusal_unfixed_by_located",
        turns: named_twice,
        prompt: PROMPT,
        heal: Heal::Step { step: 4, refusals: 3 },
    },
];
/// A control character in the previous turn, unnamed.
fn previous_control() -> Vec<Message> {
    vec![
        user("a previous note with a soh \u{1} in it"),
        reply(vec![ContentBlock::text("noted")]),
    ]
}

/// Plain text the API refuses without naming it, in the previous turn.
fn previous_marker() -> Vec<Message> {
    vec![
        user("a previous note with @@unnamed-poison@@ in it"),
        reply(vec![ContentBlock::text("noted")]),
    ]
}

/// The same unnamed plain text, deep in history, with a benign turn after it (the previous turn).
fn unnamed_marker_deep_turns() -> Vec<Message> {
    vec![
        user("an older note with @@unnamed-poison@@ in it"),
        reply(vec![ContentBlock::text("noted")]),
        user("a benign previous note"),
        reply(vec![ContentBlock::text("ok")]),
    ]
}

/// Named plain text in two older turns, and a benign previous turn: the located repair fixes one, the other is named again.
fn named_twice() -> Vec<Message> {
    vec![
        user("first old @@named-poison@@"),
        reply(vec![ContentBlock::text("ok")]),
        user("second old @@named-poison@@"),
        reply(vec![ContentBlock::text("ok")]),
        user("a benign previous note"),
        reply(vec![ContentBlock::text("ok")]),
    ]
}

/// A control character in an older turn, unnamed.
fn unnamed_control_deep() -> Vec<Message> {
    vec![
        user("an older note with a soh \u{1} in it"),
        reply(vec![ContentBlock::text("noted")]),
    ]
}

/// Plain text the API refuses without naming it, in an older turn.
fn unnamed_marker_deep() -> Vec<Message> {
    unnamed_marker_deep_turns()
}

/// The binary run on `session` with `prompt`: a print run, with the mock as the Anthropic endpoint.
async fn run(root: &Path, session: &Path, mock: &MockAnthropic, prompt: &str) -> std::process::Output {
    let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": "[REDACTED:Generic Password Field]"}}});
    std::fs::write(root.join("agent/models.json"), models.to_string()).unwrap();
    Command::new(bin())
        .arg("--session")
        .arg(session)
        .args(["--model", &format!("anthropic/{MODEL}"), "-p", prompt])
        .current_dir(root.join("cwd"))
        .env("SPIDAIR_AGENT_DIR", root.join("agent"))
        .env("HOME", root.join("home"))
        .isolate_state(&root.join("home"))
        .env("SPIDAIR_CONFIG", root.join("no-config.json"))
        .env("SPIDAIR_PROFILE", "interactive")
        .env("SPIDAIR_SEARXNG_URL", "http://127.0.0.1:9")
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap()
}

/// The refusals (`request refused (400)`) the engine logged so far.
fn refusals(root: &Path) -> usize {
    std::fs::read_to_string(root.join("agent/spidair.log"))
        .unwrap_or_default()
        .matches("request refused (400):")
        .count()
}

/// The repair entries of the session file, by their JSON form.
fn repairs(session: &Path) -> usize {
    std::fs::read_to_string(session)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["type"] == "repair")
        .count()
}

/// The settings the engine wrote on the last assistant message of `session`: the request settings and the thinking level
/// (the fields a resumed session's first request is checked against). The corpus's own assistant messages take them, so the
/// poisoned history is one the engine would have written.
fn last_assistant_settings(session: &Path) -> (Option<String>, Option<String>) {
    let entries: Vec<Value> = std::fs::read_to_string(session)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|entry: &Value| entry["type"] == "message" && entry["message"]["role"] == "assistant")
        .collect();
    let Some(last) = entries.last() else {
        panic!("the setup run wrote an assistant message");
    };
    let last = &last["message"];
    (
        last["requestSettings"].as_str().map(str::to_owned),
        last["thinkingLevel"].as_str().map(str::to_owned),
    )
}

/// The poisoned turns with the engine's settings on each assistant message (see [`last_assistant_settings`]).
fn stamp(turns: &mut [Message], settings: &(Option<String>, Option<String>)) {
    for turn in turns {
        if let Message::Assistant(a) = turn {
            a.request_settings.clone_from(&settings.0);
            a.thinking_level.clone_from(&settings.1);
        }
    }
}

/// Appends `turns` to the session file, through the session API.
fn append_turns(session: &Path, turns: Vec<Message>) {
    let mut opened = Session::open(session).unwrap();
    for turn in turns {
        opened.append_message(turn).unwrap();
    }
}

/// The root directory of a run: the agent's config, the working directory and the home.
fn root_dir(name: &str) -> tempfile::TempDir {
    let root = tempfile::Builder::new().prefix(name).tempdir().unwrap();
    for dir in ["agent", "cwd", "home"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    std::fs::write(
        root.path().join("agent/settings.json"),
        json!({"defaultProvider": "anthropic", "defaultModel": MODEL}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.path().join("agent/spidair-local.json"),
        r#"{"browser":"/nonexistent/chromium-for-tests"}"#,
    )
    .unwrap();
    root
}

/// The notices of the repairs the session recorded: the step that healed the class, by its number (`session repair (step N,`).
fn heal_notices(session: &Path) -> Vec<String> {
    std::fs::read_to_string(session)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["type"] == "custom_message")
        .filter_map(|entry| entry["content"].as_str().map(str::to_owned))
        .filter(|text| text.starts_with("session repair (step "))
        .collect()
}

/// The compaction entries of the session file (the local summary of step 4 is one).
fn compactions(session: &Path) -> usize {
    std::fs::read_to_string(session)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["type"] == "compaction")
        .count()
}

/// The heal of a class, as its expectation says: the refusals, the step's notice, and its record (the repairs, or the
/// compaction of step 4).
fn check_heal(session: &Path, refused_first: usize, expect: Heal) {
    match expect {
        Heal::Prevented => {
            assert_eq!(refused_first, 0, "a class the builder keeps valid is never refused");
            assert_eq!(repairs(session), 0, "and needs no repair");
            assert!(heal_notices(session).is_empty(), "and no notice");
        }
        Heal::Step { step, refusals } => {
            assert_eq!(refused_first, refusals, "the refusals before the step that heals it");
            let notices = heal_notices(session);
            assert!(
                notices
                    .iter()
                    .any(|n| n.starts_with(&format!("session repair (step {step},"))),
                "the step {step} notice is in the session: {notices:?}"
            );
            if step == 4 {
                assert_eq!(compactions(session), 1, "the local summary is recorded once");
            } else {
                assert!(repairs(session) >= 1, "the repair is recorded");
            }
        }
    }
}

/// A class's poisoned history answers the next prompt, in the process that meets it and in a resumed one. The history starts
/// with a run of the engine itself (the setup prompt), so the session holds what the engine wrote; the poisoned turns follow it.
/// With `expect`, the heal is checked: the refusals, the step's notice in the session, and its record (repairs, or the
/// summary for step 4). The next prompt is refused nothing: the repair persists.
async fn answers_the_next_prompt(name: &str, mut turns: Vec<Message>, prompt: &str, expect: Option<Heal>) {
    let root = root_dir(name);
    let session = root.path().join("session.jsonl");
    let mock = MockAnthropic::start(vec![
        Reply::Text("earlier answer".into()),
        Reply::Text("answered".into()),
        Reply::Text("answered again".into()),
    ])
    .await;
    let setup = run(root.path(), &session, &mock, "the setup prompt").await;
    assert!(setup.status.success(), "the setup prompt failed: {setup:?}");
    stamp(&mut turns, &last_assistant_settings(&session));
    // Imported system sections fold into the system prompt, which changes the prefix of the first request after them: a
    // bust the mock is told of. A repair or a local summary changes the history the request is built from: the same.
    // The declaration is consumed by the first request that changes nothing or everything, so it costs the other classes
    // nothing (it is not a refusal of the API, and the engine does not announce it: see the change record).
    mock.expect_bust("the history was repaired or summarised by the self-heal");
    append_turns(&session, turns);

    let first = run(root.path(), &session, &mock, prompt).await;
    assert!(first.status.success(), "the first prompt failed: {first:?}");
    assert!(
        String::from_utf8_lossy(&first.stdout).contains("answered"),
        "the first prompt is answered: {first:?}"
    );
    let refused_first = refusals(root.path());
    mock.expect_refusals(refused_first); // the engine logs every refusal it gets
    if let Some(expect) = expect {
        check_heal(&root.path().join("session.jsonl"), refused_first, expect);
    }
    // The resumed process adds its tools again after a local summary: the engine announces that bust before the request
    // (setup, `announce_local_summary`), so the mock accepts the announcement in the log.
    mock.accept_announced_busts(root.path().join("agent/spidair.log"));
    let next = run(root.path(), &session, &mock, "the next prompt").await;
    let log = std::fs::read_to_string(root.path().join("agent/spidair.log")).unwrap_or_default();
    assert!(
        next.status.success(),
        "the resumed session's prompt failed: {next:?}\nlog: {log}"
    );
    assert!(
        String::from_utf8_lossy(&next.stdout).contains("answered again"),
        "the resumed session answers the next prompt: {next:?}"
    );
    assert_eq!(
        refusals(root.path()),
        refused_first,
        "the resumed session is refused nothing: the repair persists"
    );
}

/// Runs class `index` of the corpus through [`answers_the_next_prompt`], with the heal it expects.
async fn run_class(index: usize) {
    let class = &CORPUS[index];
    answers_the_next_prompt(class.name, (class.turns)(), class.prompt, Some(class.heal)).await;
}

#[tokio::test]
async fn oversized_image_8001px_answers_the_next_prompt() {
    run_class(0).await;
}

#[tokio::test]
async fn many_images_2500px_answers_the_next_prompt() {
    run_class(1).await;
}

#[tokio::test]
async fn image_over_5mb_answers_the_next_prompt() {
    run_class(2).await;
}

#[tokio::test]
async fn invalid_base64_image_is_repaired_and_the_next_prompt_answers() {
    run_class(3).await;
}

#[tokio::test]
async fn wrong_media_type_is_repaired_and_the_next_prompt_answers() {
    run_class(4).await;
}

#[tokio::test]
async fn corrupt_png_bytes_are_repaired_and_the_next_prompt_answers() {
    run_class(5).await;
}

#[tokio::test]
async fn empty_text_block_answers_the_next_prompt() {
    run_class(6).await;
}

#[tokio::test]
async fn whitespace_text_block_answers_the_next_prompt() {
    run_class(7).await;
}

#[tokio::test]
async fn two_system_turns_answer_the_next_prompt() {
    run_class(8).await;
}

#[tokio::test]
async fn orphan_tool_result_answers_the_next_prompt() {
    run_class(9).await;
}

#[tokio::test]
async fn tool_use_without_result_answers_the_next_prompt() {
    run_class(10).await;
}

#[tokio::test]
async fn thinking_bad_signature_is_repaired_and_the_next_prompt_answers() {
    run_class(11).await;
}

#[tokio::test]
async fn tool_result_over_size_limit_is_repaired_and_the_next_prompt_answers() {
    run_class(12).await;
}

#[tokio::test]
async fn unknown_rejection_with_index_is_repaired_and_the_next_prompt_answers() {
    run_class(13).await;
}

#[tokio::test]
async fn unnamed_control_char_in_the_previous_turn_is_sanitized_and_the_next_prompt_answers() {
    run_class(14).await;
}

#[tokio::test]
async fn unnamed_control_char_deep_is_sanitized_and_the_next_prompt_answers() {
    run_class(15).await;
}

#[tokio::test]
async fn unnamed_marker_in_the_previous_turn_is_noted_and_the_next_prompt_answers() {
    run_class(16).await;
}

#[tokio::test]
async fn unnamed_marker_deep_is_summarised_locally_and_the_next_prompt_answers() {
    run_class(17).await;
}

#[tokio::test]
async fn a_named_refusal_the_located_repair_cannot_fix_is_healed_by_the_local_summary() {
    run_class(18).await;
}

/// The user messages of a request body, as their text (a string content or the text blocks of a list).
fn request_user_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "user")
        .map(|m| match &m["content"] {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        })
        .collect()
}

/// A refusal about the new prompt itself (a control character the user typed) drops the prompt and its response from the
/// session: the request is refused, nothing is repaired or summarised, the error says the prompt is kept as a draft, and
/// the prompt is in neither the next request nor a resumed session. The draft sent again is the one user message of its
/// text the next request holds.
#[tokio::test]
async fn a_refused_new_prompt_is_dropped_and_the_edited_draft_is_sent_once() {
    let root = root_dir("refused-prompt");
    let session = root.path().join("session.jsonl");
    let mock = MockAnthropic::start(vec![
        Reply::Text("earlier answer".into()),
        Reply::Text("answered again".into()),
    ])
    .await;
    let setup = run(root.path(), &session, &mock, "the setup prompt").await;
    assert!(setup.status.success(), "the setup prompt failed: {setup:?}");

    mock.expect_refusals(1);
    let refused = run(root.path(), &session, &mock, "a soh \u{1} the user typed").await;
    assert!(
        !refused.status.success(),
        "the refused prompt fails the run: {refused:?}"
    );
    assert_eq!(repairs(&session), 0, "nothing is repaired");
    assert_eq!(compactions(&session), 0, "nothing is summarised");
    assert_eq!(
        refusals(root.path()),
        1,
        "the new prompt is refused once, and not retried"
    );
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        shown.contains("kept as a draft"),
        "the error says the prompt is kept as a draft: {shown}"
    );
    let resumed = Session::open(&session).unwrap().build_context().unwrap();
    assert!(
        !serde_json::to_string(&resumed.messages).unwrap().contains("soh"),
        "a resumed session's context leaves the refused prompt out"
    );

    let edited = run(root.path(), &session, &mock, "the user typed, edited").await;
    assert!(edited.status.success(), "the edited draft failed: {edited:?}");
    assert!(
        String::from_utf8_lossy(&edited.stdout).contains("answered again"),
        "the edited draft is answered: {edited:?}"
    );
    let sent = mock.requests().pop().expect("the edited draft's request");
    let texts = request_user_texts(&sent);
    assert_eq!(
        texts.iter().filter(|t| t.contains("the user typed, edited")).count(),
        1,
        "the edited draft is one user message: {texts:?}"
    );
    assert!(
        !sent.to_string().contains("soh"),
        "the refused prompt is not in the next request"
    );
}

/// The property: a random class of the corpus, at a random place in a random history, is answered as the next prompt. Every
/// class counts, the unnamed ones at any depth: the ladder heals each within its retries.
#[test]
fn a_random_poison_at_a_random_place_answers_the_next_prompt() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut runner = proptest::test_runner::TestRunner::new(proptest::test_runner::Config {
        cases: 8,
        ..proptest::test_runner::Config::default()
    });
    let strategy = (0..CORPUS.len(), 0usize..4, 0usize..3);
    runner
        .run(&strategy, |(class, before, after)| {
            let class = &CORPUS[class];
            let mut turns = Vec::new();
            for i in 0..before {
                turns.push(user(format!("question {i}")));
                turns.push(reply(vec![ContentBlock::text(format!("answer {i}"))]));
            }
            turns.extend((class.turns)());
            for i in 0..after {
                turns.push(user(format!("follow-up {i}")));
                turns.push(reply(vec![ContentBlock::text(format!("reply {i}"))]));
            }
            runtime.block_on(answers_the_next_prompt(class.name, turns, class.prompt, None));
            Ok(())
        })
        .unwrap();
}
