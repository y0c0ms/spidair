//! The Anthropic `tools` array: Pi's `convertTools`, strict tools, and native mid-conversation tool changes.
//!
//! A request's `tools` array is part of the cached prompt prefix. For a model with native tool changes it is fixed
//! at what the session's first request declared, and a tool loaded later is a `tool_addition` block of a
//! mid-conversation system message (see [`crate::native_tools`]); every other model sends the list it has.

use serde_json::{Value, json};
use spidair_types::{ConstrainedSampling, Model, StreamRequest, StrictMode, ToolAnchor, ToolDef};

use crate::anthropic::to_claude_code_name;
use crate::convert::compat_bool;
use crate::native_tools::{Change, ToolChanges, tool_names};
use crate::strict::{anthropic_unsupported_keyword, make_strict_json_schema, resolve_strict};

/// The beta of native mid-conversation tool changes (`tool_addition` / `tool_removal` blocks).
pub(crate) const INLINE_TOOLS_BETA: &str = "inline-tools-2026-09-15";

/// Pi's `DEFERRED_TOOL_PLACEHOLDER`: Anthropic adds hidden prompt scaffolding for mid-conversation tool changes, so
/// the first request declares this deferred tool next to the active ones and that scaffolding stays in the cached
/// prefix (Pi measured a full cache miss without it). The model cannot call it; Anthropic rejects a tool list whose
/// tools are all deferred, so it is never sent alone.
pub(crate) fn deferred_placeholder() -> Value {
    json!({
        "name": "__pi_deferred_placeholder__",
        "description": "Reserved placeholder. Never available. Never call this.",
        "input_schema": {"type": "object", "properties": {}, "required": []},
        "defer_loading": true,
    })
}

/// Native mid-conversation tool changes (Pi's `nativeToolChanges`): the model takes a later tool as a block of a
/// mid-conversation system message instead of a new entry in `tools`.
pub(crate) fn native_tool_changes(model: &Model) -> bool {
    compat_bool(model, "supportsMidConvoSystemMessages") == Some(true)
        && compat_bool(model, "supportsMidConvoToolChanges") == Some(true)
}

/// Strict-tools settings of one request (Pi's `supportsStrictTools` compat and `disablePreferredStrictTools`).
#[derive(Clone, Copy)]
pub(crate) struct StrictOpts {
    pub(crate) supported: bool,
    pub(crate) disable_preferred: bool,
}

/// How a request's tools are converted (Pi's `convertTools` arguments).
#[derive(Clone)]
pub(crate) struct ToolOpts {
    pub(crate) oauth: bool,
    pub(crate) eager: bool,
    /// `cache_control` for the last tool, when the model takes markers on tools.
    pub(crate) cache: Option<Value>,
    pub(crate) strict: StrictOpts,
}

/// The tools of a request.
pub(crate) struct Declared {
    /// The `tools` array, when the request has tools.
    pub(crate) tools: Option<Value>,
    /// The tool changes as mid-conversation system messages.
    pub(crate) inserts: Vec<Insert>,
    /// The names a reply may call.
    pub(crate) names: Vec<String>,
    /// Whether a tool was sent strict because it prefers strictness.
    pub(crate) has_preferred: bool,
}

/// Converts the request's tools: the whole list for a model without native tool changes, else the session's fixed
/// list (with Pi's deferred placeholder) and a system message per recorded change. A change goes after the turn it is
/// anchored to: `marks` maps the request's messages to the prepared conversation (see `convert::transform_marked`), so
/// the anchor's message gives the prepared index the change follows.
pub(crate) fn declare_tools(
    req: &StreamRequest,
    native: bool,
    marks: &[usize],
    opts: &ToolOpts,
    tool_changes: &ToolChanges,
) -> spidair_types::Result<Declared> {
    if req.tools.is_empty() {
        return Ok(Declared {
            tools: None,
            inserts: Vec::new(),
            names: Vec::new(),
            has_preferred: false,
        });
    }
    if !native {
        let (tools, has_preferred) = tools(&req.tools, opts)?;
        return Ok(Declared {
            tools: Some(tools),
            inserts: Vec::new(),
            names: req.tools.iter().map(|t| t.name.clone()).collect(),
            has_preferred,
        });
    }
    let turns = ToolAnchor::turns(&req.messages);
    let anchors: Vec<ToolAnchor> = turns.iter().map(|(_, anchor)| anchor.clone()).collect();
    let resolved = tool_changes.resolve(req.session_id.as_deref(), &req.tools, &anchors, req.tool_loads.as_ref());
    let (mut tools, mut has_preferred) = tools(&resolved.declared, opts)?;
    if let Value::Array(items) = &mut tools {
        items.push(deferred_placeholder());
    }
    let mut inserts = Vec::with_capacity(resolved.changes.len());
    for change in &resolved.changes {
        let (content, prefers) = change_blocks(change, opts)?;
        has_preferred |= prefers;
        // The prepared index of the turn the change goes after. A turn no longer in the request (or none) puts the change
        // at the front, which `anthropic::messages` opens as a user turn.
        let at = change
            .anchor
            .as_ref()
            .and_then(|anchor| turns.iter().rev().find(|(_, turn)| turn == anchor))
            .map(|(index, _)| marks[*index]);
        inserts.push(Insert { at, content });
    }
    Ok(Declared {
        tools: Some(tools),
        inserts,
        names: tool_names(&resolved),
        has_preferred,
    })
}

/// Pi's `convertTools`. Returns the tools and whether any was sent strict because it prefers strictness.
pub(crate) fn tools(defs: &[ToolDef], opts: &ToolOpts) -> spidair_types::Result<(Value, bool)> {
    let last = defs.len().saturating_sub(1);
    let mut prefers_strict = false;
    let mut out = Vec::with_capacity(defs.len());
    for (i, def) in defs.iter().enumerate() {
        let (mut tool, prefers) = tool_json(def, opts)?;
        prefers_strict |= prefers;
        if let Some(cc) = opts.cache.as_ref().filter(|_| i == last) {
            tool["cache_control"] = cc.clone();
        }
        out.push(tool);
    }
    Ok((Value::Array(out), prefers_strict))
}

/// One tool as Pi's `convertTools` sends it; also whether it was sent strict because it prefers strictness.
pub(crate) fn tool_json(def: &ToolDef, opts: &ToolOpts) -> spidair_types::Result<(Value, bool)> {
    let strict_schema = strict_schema(def, opts.strict)?;
    let is_strict = strict_schema.is_some();
    let prefers = matches!(
        def.constrained_sampling,
        Some(ConstrainedSampling::JsonSchema {
            strict: StrictMode::Prefer
        })
    );
    let p = strict_schema.as_ref().unwrap_or(&def.parameters);
    let mut legacy = json!({
        "type": "object",
        "properties": p.get("properties").cloned().unwrap_or_else(|| json!({})),
        "required": p.get("required").cloned().unwrap_or_else(|| json!([])),
    });
    for key in ["additionalProperties", "$schema", "$defs", "definitions"] {
        if let Some(v) = p.get(key) {
            legacy[key] = v.clone();
        }
    }
    // Pi's `{...strict, ...legacy}`: the legacy keys win over the strict schema's own.
    let input_schema = match strict_schema {
        Some(mut merged) => {
            if let (Some(target), Value::Object(legacy)) = (merged.as_object_mut(), legacy) {
                target.extend(legacy);
            }
            merged
        }
        None => legacy,
    };
    let name = if opts.oauth {
        to_claude_code_name(&def.name)
    } else {
        def.name.clone()
    };
    let mut tool = json!({"name": name, "description": def.description, "input_schema": input_schema});
    if opts.eager {
        tool["eager_input_streaming"] = json!(true);
    }
    if is_strict {
        tool["strict"] = json!(true);
    }
    Ok((tool, prefers && is_strict))
}

/// A mid-conversation system message that declares tool changes, after the prepared message of the turn it is anchored to
/// (`None`: before the first message).
pub(crate) struct Insert {
    /// The prepared index of the anchored turn's message.
    pub(crate) at: Option<usize>,
    pub(crate) content: Vec<Value>,
}

impl Insert {
    /// The mid-conversation system message of this tool change.
    pub(crate) fn message(&self) -> Value {
        json!({"role": "system", "content": self.content})
    }
}

/// The `tool_removal` and `tool_addition` blocks of one change (Pi's `convertMessages`): a name that is both removed and
/// added in one change sends only the addition. Also reports whether an added tool was
/// sent strict because it prefers strictness.
pub(crate) fn change_blocks(change: &Change, opts: &ToolOpts) -> spidair_types::Result<(Vec<Value>, bool)> {
    let mut prefers_strict = false;
    let mut blocks = Vec::with_capacity(change.added.len() + change.removed.len());
    for name in &change.removed {
        if change.added.iter().any(|def| def.name == *name) {
            continue;
        }
        let name = if opts.oauth {
            to_claude_code_name(name)
        } else {
            name.clone()
        };
        blocks.push(json!({"type": "tool_removal", "tool": {"type": "tool_reference", "name": name}}));
    }
    for def in &change.added {
        let (definition, prefers) = tool_json(def, opts)?;
        prefers_strict |= prefers;
        blocks.push(json!({"type": "tool_addition", "tool": {"type": "tool_definition", "definition": definition}}));
    }
    Ok((blocks, prefers_strict))
}

/// The strict schema of `def` when it is sent strict (Pi's `resolveJsonSchemaStrictSampling` with
/// `getJsonSchemaToolParameters`); `None` for a non-strict tool. A `require` tool that cannot be strict is a build
/// error with Pi's message.
pub(crate) fn strict_schema(def: &ToolDef, strict: StrictOpts) -> spidair_types::Result<Option<Value>> {
    let Some(ConstrainedSampling::JsonSchema { strict: mode }) = def.constrained_sampling else {
        return Ok(None);
    };
    if mode == StrictMode::Prefer && strict.disable_preferred {
        return Ok(None);
    }
    let require = mode == StrictMode::Require;
    let convert_error = |reason: String| {
        spidair_types::Error::Config(format!(
            "Tool \"{}\" requires JSON-schema constrained sampling, but {reason}.",
            def.name
        ))
    };
    let on = resolve_strict(
        &def.parameters,
        require,
        strict.supported,
        &anthropic_unsupported_keyword,
    )
    .map_err(convert_error)?;
    if !on {
        return Ok(None);
    }
    make_strict_json_schema(&def.parameters, &anthropic_unsupported_keyword)
        .map(Some)
        .map_err(convert_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ_INPUT: &str = include_str!("../tests/fixtures/strict/read.input.json");

    fn prefer_tool(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: format!("{name} tool"),
            parameters: serde_json::from_str(READ_INPUT).expect("fixture is valid JSON"),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Prefer,
            }),
        }
    }

    fn plain_tool(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: "does it".into(),
            parameters: json!({"type": "object"}),
            constrained_sampling: None,
        }
    }

    fn opts(supported: bool) -> ToolOpts {
        ToolOpts {
            oauth: false,
            eager: true,
            cache: None,
            strict: StrictOpts {
                supported,
                disable_preferred: false,
            },
        }
    }

    #[test]
    fn native_tool_changes_need_both_compat_switches() {
        let with = |compat: Value| Model {
            compat: Some(compat),
            ..Model::default()
        };
        assert!(native_tool_changes(&with(
            json!({"supportsMidConvoSystemMessages": true, "supportsMidConvoToolChanges": true})
        )));
        assert!(!native_tool_changes(&with(
            json!({"supportsMidConvoSystemMessages": true})
        )));
        assert!(!native_tool_changes(&with(
            json!({"supportsMidConvoToolChanges": true})
        )));
    }

    #[test]
    fn a_change_that_removes_and_re_adds_a_tool_sends_only_the_addition() {
        let change = Change {
            anchor: None,
            added: vec![plain_tool("bash")],
            removed: vec!["bash".into()],
        };
        let (blocks, _) = change_blocks(&change, &opts(false)).unwrap();
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        assert_eq!(blocks[0]["type"], "tool_addition");
    }

    #[test]
    fn a_withdrawn_tool_is_removed_in_the_same_change_as_a_new_one() {
        let change = Change {
            anchor: None,
            added: vec![plain_tool("web_search")],
            removed: vec!["bash".into()],
        };
        let (blocks, _) = change_blocks(&change, &opts(false)).unwrap();
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert_eq!(blocks[0]["type"], "tool_removal");
        assert_eq!(blocks[0]["tool"]["name"], "bash");
        assert_eq!(blocks[1]["type"], "tool_addition");
    }

    #[test]
    fn a_change_reports_whether_an_added_tool_prefers_strictness() {
        let strict = Change {
            anchor: None,
            added: vec![prefer_tool("lookup")],
            removed: Vec::new(),
        };
        assert!(change_blocks(&strict, &opts(true)).unwrap().1);
        let plain = Change {
            anchor: None,
            added: vec![plain_tool("bash")],
            removed: Vec::new(),
        };
        assert!(!change_blocks(&plain, &opts(true)).unwrap().1);
    }

    #[test]
    fn a_declared_strict_tool_still_prefers_strictness_after_a_plain_tool_is_added() {
        let changes = ToolChanges::default();
        let mut req = StreamRequest::new(Model::default());
        req.session_id = Some("s".into());
        req.tools = vec![prefer_tool("read")];
        declare_tools(&req, true, &[0], &opts(true), &changes).unwrap();
        req.tools.push(plain_tool("web_search"));
        let later = declare_tools(&req, true, &[0, 0], &opts(true), &changes).unwrap();
        assert_eq!(later.inserts.len(), 1, "the added tool is a change");
        assert!(later.has_preferred, "the declared strict tool still prefers strictness");
    }
}
