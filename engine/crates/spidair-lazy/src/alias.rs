//! Node's names for the engine's own tools.
//!
//! A session compacted by Node's pi-vcc extension carries a summary that tells the model to call `vcc_recall`, and
//! pi-tuck (its rename) writes `tuck_recall`; both are Node's names for the engine's `recall` tool (Node
//! `isRecallTool` accepts the two). The name arrives in a resumed session's history, not in a tool list, so the
//! engine answers to it wherever it resolves a call by name instead of declaring a second tool.

/// `(Node's tool name, the engine's tool)`.
const ALIASES: &[(&str, &str)] = &[("vcc_recall", "recall"), ("tuck_recall", "recall")];

/// The engine's tool that serves a call to `name`, when `name` is Node's name for one.
pub fn engine_tool(name: &str) -> Option<&'static str> {
    ALIASES
        .iter()
        .find(|(node, _)| *node == name)
        .map(|&(_, engine)| engine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_recall_names_are_the_engines_recall_tool() {
        assert_eq!(engine_tool("vcc_recall"), Some("recall"));
        assert_eq!(engine_tool("tuck_recall"), Some("recall"));
        assert_eq!(engine_tool("recall"), None, "an engine name is not an alias");
        assert_eq!(engine_tool("vcc_search"), None);
        for (node, engine) in ALIASES {
            assert_ne!(node, engine, "{node} aliases a different tool");
        }
    }
}
