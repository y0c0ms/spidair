//! The `ask_user_question` tool: asks the user one to four questions through a host (TUI or RPC) and returns their
//! answers as text for the model.

use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::sync::oneshot;

use crate::format::{DECLINE_MESSAGE, format_answers, unanswered};
use crate::model::{Answers, AskRequest, AskSender, Questionnaire};
use crate::params::{MAX_HEADER_CHARS, MAX_LABEL_CHARS, MAX_OPTIONS, MAX_QUESTIONS, MIN_OPTIONS};

/// The name the model calls the tool by.
pub const TOOL_NAME: &str = "ask_user_question";

const NO_UI: &str = "Error: UI not available (running in non-interactive mode)";

/// What the model reads about the tool. Copied from rpiv-ask-user-question (`DEFAULT_TOOL_DESCRIPTION`).
const DESCRIPTION: &str = r#"Ask the user one or more structured questions during execution. Use when you need to:
1. Gather user preferences or requirements
2. Clarify ambiguous instructions
3. Get decisions on implementation choices as you work
4. Offer choices to the user about what direction to take

Usage notes:
- Users can type a custom answer via the automatically appended "Type something." row on every question or press Esc to abandon the questionnaire. Do NOT author "Other" or "Type something." labels yourself — reserved labels are rejected at runtime.
- Use multiSelect: true when multiple answers are valid. The "Type something." row is available on every question, including when options carry a `preview`; in preview mode it expands to the full pane width while typing so the custom answer is not cramped into the narrow options column.
- If you recommend a specific option, make that the first option in the list and add "(Recommended)" at the end of the label.

Preview feature:
Use the optional `preview` field on options when presenting concrete artifacts that users need to visually compare:
- ASCII mockups of UI layouts or components
- Code snippets showing different implementations
- Diagram variations
- Configuration examples

Preview content is rendered as markdown in a monospace box. Multi-line text with newlines is supported. When any option has a preview, the UI switches to a side-by-side layout with a vertical option list on the left and preview on the right. Do not use previews for simple preference questions where labels and descriptions suffice. Note: previews are only supported for single-select questions (not multiSelect)."#;

/// The `ask_user_question` tool. Calls go to the host over `ask`; with no host able to answer, the call fails with
/// the no-UI text.
pub fn tool(ask: AskSender) -> impl Tool {
    AskUserTool { ask }
}

struct AskUserTool {
    ask: AskSender,
}

impl Tool for AskUserTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: schema(),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move { Ok(ToolOutcome::Done(ask(&self.ask, args, &ctx.cancel).await?)) })
    }
}

/// The whole call: validate, hand the questionnaire to the host, wait for its reply (or cancellation).
async fn ask(sender: &AskSender, args: Value, cancel: &CancelToken) -> Result<ToolOutput> {
    if sender.is_closed() {
        return Ok(no_ui());
    }
    let questionnaire = match Questionnaire::from_args(args) {
        Ok(questionnaire) => questionnaire,
        Err(rejection) => {
            return Ok(ToolOutput::text(rejection.message).with_details(json!({
                "answers": [], "cancelled": true, "error": rejection.code,
            })));
        }
    };
    let (reply, outcome) = oneshot::channel();
    let request = AskRequest {
        questionnaire: questionnaire.clone(),
        reply,
    };
    if sender.send(request).is_err() {
        return Ok(no_ui());
    }
    match cancel.run_until_cancelled(outcome).await {
        None => Err(spidair_types::Error::Aborted),
        Some(Err(_)) => Ok(no_ui()),
        Some(Ok(None)) => Ok(declined()),
        Some(Ok(Some(answers))) => Ok(answered(&questionnaire, &answers)),
    }
}

fn no_ui() -> ToolOutput {
    ToolOutput::text(NO_UI).with_details(json!({"answers": [], "cancelled": true, "error": "no_ui"}))
}

fn declined() -> ToolOutput {
    ToolOutput::text(DECLINE_MESSAGE).with_details(json!({"answers": [], "cancelled": true}))
}

fn answered(questionnaire: &Questionnaire, answers: &Answers) -> ToolOutput {
    let missing = unanswered(questionnaire, answers);
    let text = format_answers(questionnaire, Some(answers));
    let details = if missing.is_empty() {
        json!({"answers": answers, "cancelled": false})
    } else {
        json!({"answers": answers, "cancelled": false, "unanswered": missing})
    };
    ToolOutput::text(text).with_details(details)
}

/// The JSON schema of the arguments (rpiv `QuestionParamsSchema`).
fn schema() -> Value {
    let preview = "Optional preview content rendered when this option is focused. Use for mockups, code snippets, or \
                   visual comparisons that help users compare options. See the tool description for the expected \
                   content format.";
    json!({
        "type": "object",
        "required": ["questions"],
        "properties": {
            "questions": {
                "type": "array",
                "description": format!("Questions to ask the user (1-{MAX_QUESTIONS} questions)"),
                "minItems": 1,
                "maxItems": MAX_QUESTIONS,
                "items": {
                    "type": "object",
                    "required": ["question", "header", "options"],
                    "properties": {
                        "question": {
                            "type": "string",
                            "description": "The complete question to ask the user. Should be clear, specific, and end with a question mark. Example: \"Which library should we use for date formatting?\" If multiSelect is true, phrase it accordingly, e.g. \"Which features do you want to enable?\""
                        },
                        "header": {
                            "type": "string",
                            "maxLength": MAX_HEADER_CHARS,
                            "description": format!("MAX {MAX_HEADER_CHARS} CHARACTERS — hard limit, requests over the limit are rejected. Very short chip/tag shown next to the question. Examples: \"Auth method\", \"Library\", \"Approach\".")
                        },
                        "options": {
                            "type": "array",
                            "minItems": MIN_OPTIONS,
                            "maxItems": MAX_OPTIONS,
                            "description": "The available choices for this question. Must have 2-4 options. Each option should be a distinct, mutually exclusive choice (unless multiSelect is enabled). The 'Type something.' row is appended automatically — do NOT author it.",
                            "items": {
                                "type": "object",
                                "required": ["label", "description"],
                                "properties": {
                                    "label": {
                                        "type": "string",
                                        "maxLength": MAX_LABEL_CHARS,
                                        "description": format!("MAX {MAX_LABEL_CHARS} CHARACTERS — hard limit, requests over the limit are rejected. The display text for this option that the user will see and select. Should be concise (1-5 words) and clearly describe the choice.")
                                    },
                                    "description": {
                                        "type": "string",
                                        "description": "Explanation of what this option means or what will happen if chosen. Useful for providing context about trade-offs or implications."
                                    },
                                    "preview": {"type": "string", "description": preview}
                                }
                            }
                        },
                        "multiSelect": {
                            "type": "boolean",
                            "default": false,
                            "description": "Set to true to allow the user to select multiple options instead of just one. Use when choices are not mutually exclusive."
                        }
                    }
                }
            }
        }
    })
}
