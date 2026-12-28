//! The `/model` panel's groups and rows (Node's `catalog.ts`, `modelGroups` and `modelFooter`): one group per provider,
//! favourites first within a provider, and a Favourites group on top when any model is starred. Pure: the host's
//! [`ModelInfo`]s in, pane groups out.

use crate::commands::ModelInfo;
use crate::overlay::pane::{Group, Row};

/// The mark before a group or row that is signed in or current (`●`).
const MARK: &str = "●";
/// After the id of a model the operator marked for subagents (`subagent: true` in `models.json` or in a catalog that
/// says so; Ctrl+D / Alt+D puts it on and takes it off). Only a marked model may run a subagent.
const SUB: &str = "[sub]";
/// After the id of a model models.dev no longer lists (kept, never deleted, unless `models.json` overrides it).
const STALE: &str = "[stale]";
/// The mark before a row that is not the current model.
const NOT_CURRENT: &str = " ";
/// The Favourites group's label (Node's `favoriteGroup`).
const FAVOURITES: &str = "Favourites";

/// Added to the label of a provider group whose models come from an external provider process.
const EXTERNAL_SUFFIX: &str = " · external";

/// The key a model is starred and matched by: `provider/id`.
pub(super) fn key(model: &ModelInfo) -> String {
    format!("{}/{}", model.provider, model.id)
}

/// The models a subagent picker offers: [`spidair_types::subagent_may_run`] over the panel's models — the capable
/// ones, narrowed to an agent's `subagentModels:` list when `allowed` is one (`None` narrows nothing). Returns the
/// models to show and how many were left out. The `subagent` tool's accepted set is that same call over the host's
/// models, so the picker cannot offer what the tool refuses, or the other way round.
pub(super) fn offered(models: &[ModelInfo], allowed: Option<&[String]>) -> (Vec<ModelInfo>, usize) {
    let kept: Vec<ModelInfo> = spidair_types::subagent_capable(models, allowed)
        .into_iter()
        .cloned()
        .collect();
    let hidden = models.len() - kept.len();
    (kept, hidden)
}

/// The subagent mark of a row: `[sub]` when the model is marked, nothing otherwise. Unmarked has one look whatever
/// the metadata says (`subagent: false` and no field mean the same: no subagent), so there is no second mark.
fn subagent_mark(model: &ModelInfo) -> Option<&'static str> {
    (model.subagent == Some(true)).then_some(SUB)
}

/// The groups of the panel: Favourites first (when any model is starred), then one group per provider, by name. Within
/// a provider a favourite sorts first, then by id.
pub(super) fn groups(models: &[ModelInfo], current: Option<&ModelInfo>, favorites: &[String]) -> Vec<Group<ModelInfo>> {
    let starred = |m: &ModelInfo| favorites.contains(&key(m));
    let is_current = |m: &ModelInfo| current.is_some_and(|c| c.provider == m.provider && c.id == m.id);
    let mut out = Vec::new();

    let mut stars: Vec<&ModelInfo> = models.iter().filter(|m| starred(m)).collect();
    stars.sort_by_key(|m| key(m));
    if !stars.is_empty() {
        out.push(Group {
            label: FAVOURITES.into(),
            mark: MARK.into(),
            rows: stars.iter().map(|m| row(m, is_current(m), true)).collect(),
            help: Vec::new(),
        });
    }

    let mut providers: Vec<&str> = models.iter().map(|m| m.provider.as_str()).collect();
    providers.sort_unstable();
    providers.dedup();
    for provider in providers {
        let mut list: Vec<&ModelInfo> = models.iter().filter(|m| m.provider == provider).collect();
        list.sort_by(|a, b| starred(b).cmp(&starred(a)).then_with(|| a.id.cmp(&b.id)));
        let external = list.iter().any(|m| m.external);
        out.push(Group {
            label: if external {
                format!("{provider}{EXTERNAL_SUFFIX}")
            } else {
                provider.into()
            },
            mark: MARK.into(),
            rows: list.iter().map(|m| row(m, is_current(m), starred(m))).collect(),
            help: Vec::new(),
        });
    }
    out
}

/// One model's row: the id, the window, thinking and price in columns, and the footer for the highlighted row.
fn row(model: &ModelInfo, current: bool, favorite: bool) -> Row<ModelInfo> {
    let window = window(model.context_window);
    let thinking = if model.reasoning { "thinking" } else { "no thinking" };
    let price = price(model.input_price, model.output_price);
    Row {
        label: label(model),
        detail: format!("{window} · {thinking} · {price}"),
        columns: Some(vec![context(model.context_window), thinking.into(), prices(model)]),
        footer: Some(footer(model, favorite)),
        favorite,
        mark: if current { MARK } else { NOT_CURRENT }.into(),
        // Unmarked is the normal state of a model, so no row is dimmed for it.
        dim: false,
        search: format!("{} {} {}", model.provider, model.id, model.label).to_lowercase(),
        value: model.clone(),
    }
}

/// The label cell: the id, then the subagent mark of [`subagent_mark`] and `[stale]` when the remote catalog no
/// longer lists it. The marks are part of the label, so the columns line up under them.
pub(super) fn label(model: &ModelInfo) -> String {
    let mut label = model.id.clone();
    if let Some(mark) = subagent_mark(model) {
        label.push(' ');
        label.push_str(mark);
    }
    if model.stale {
        label.push(' ');
        label.push_str(STALE);
    }
    label
}

/// The line under the list for the highlighted model: its id, ★ when starred, window, output limit, capabilities and
/// price (Node's `modelFooter`).
fn footer(model: &ModelInfo, favorite: bool) -> String {
    let mut parts = vec![model.id.clone()];
    if favorite {
        parts.push("★ favorite".into());
    }
    if model.external {
        parts.push("external".into());
    }
    parts.push(capability(model).into());
    if model.stale {
        parts.push("stale: models.dev no longer lists it".into());
    }
    parts.push(window(model.context_window));
    if model.max_output > 0 {
        parts.push(format!("{} out", tokens_text(model.max_output)));
    }
    if model.reasoning {
        parts.push("reasoning".into());
    }
    if model.vision {
        parts.push("vision".into());
    }
    parts.push(price(model.input_price, model.output_price));
    parts.join(" · ")
}

/// The subagent state in words, for the footer: `sub: on` for a marked model, `sub: off` otherwise (the row's `[sub]`
/// mark is the same fact; an unmarked model may not run a subagent, whatever its metadata says).
fn capability(model: &ModelInfo) -> &'static str {
    if model.subagent == Some(true) {
        "sub: on"
    } else {
        "sub: off"
    }
}

/// The context column: `128k`, `1M`; `?` when the window is unknown.
fn context(tokens: u64) -> String {
    if tokens == 0 { "?".into() } else { tokens_text(tokens) }
}

/// The price column, `$/Mtok in · out`: `3 · 15`, `?` for an unknown side.
fn prices(model: &ModelInfo) -> String {
    let side = |micros: u64| if micros == 0 { "?".to_owned() } else { dollars(micros) };
    format!("{} · {}", side(model.input_price), side(model.output_price))
}

/// `128k ctx`, `1.5M ctx`; `? ctx` when the window is unknown.
pub(super) fn window(tokens: u64) -> String {
    if tokens == 0 {
        "? ctx".into()
    } else {
        format!("{} ctx", tokens_text(tokens))
    }
}

/// A token count as the panel writes it: thousands round to the nearest `k`, millions to one decimal place (`128k`,
/// `1.5M`), as Node's `Math.round`.
fn tokens_text(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        tenths(tokens.saturating_add(50_000) / 100_000, "M")
    } else {
        format!("{}k", tokens.saturating_add(500) / 1000)
    }
}

/// `15`, `1.5` for tenths `15` with the unit: whole numbers have no decimal part.
fn tenths(tenths: u64, unit: &str) -> String {
    if tenths.is_multiple_of(10) {
        format!("{}{unit}", tenths / 10)
    } else {
        format!("{}.{}{unit}", tenths / 10, tenths % 10)
    }
}

/// `$3/$15 per 1M`, or `price unknown` when both are unknown (Node's `fmtPrice`). The prices are in millionths of a
/// dollar.
pub(super) fn price(input: u64, output: u64) -> String {
    if input == 0 && output == 0 {
        return "price unknown".into();
    }
    format!("${}/${} per 1M", dollars(input), dollars(output))
}

/// Millionths of a dollar as dollars, without trailing zeros: `3_000_000` is `3`, `300_000` is `0.3`.
fn dollars(micros: u64) -> String {
    let whole = micros / 1_000_000;
    let fraction = micros % 1_000_000;
    if fraction == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{fraction:06}").trim_end_matches('0').to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_read_like_node() {
        assert_eq!(window(0), "? ctx");
        assert_eq!(window(128_000), "128k ctx");
        assert_eq!(window(1_000_000), "1M ctx");
        assert_eq!(window(1_500_000), "1.5M ctx");
        assert_eq!(window(1_250_000), "1.3M ctx", "tenths round half up");
        assert_eq!(tokens_text(32_768), "33k");
    }

    #[test]
    fn prices_read_like_node() {
        assert_eq!(price(0, 0), "price unknown");
        assert_eq!(price(3_000_000, 15_000_000), "$3/$15 per 1M");
        assert_eq!(price(300_000, 0), "$0.3/$0 per 1M");
        assert_eq!(price(0, 1_250_000), "$0/$1.25 per 1M");
    }

    fn model(provider: &str, id: &str) -> ModelInfo {
        ModelInfo {
            provider: provider.into(),
            id: id.into(),
            label: format!("{id} name"),
            context_window: 128_000,
            ..ModelInfo::default()
        }
    }

    /// A subagent picker offers marked models only: `true` is in, `false` and absent (metadata that says nothing) are
    /// out, and the left-out ones are counted so the panel can say how many it hides.
    #[test]
    fn a_subagent_picker_offers_only_marked_models() {
        let mut incapable = model("openai", "gpt-4o");
        incapable.subagent = Some(false);
        let mut capable = model("openai", "gpt-5");
        capable.subagent = Some(true);
        let unknown = model("anthropic", "claude-sonnet-4");
        assert!(capable.subagent_capable());
        assert!(!incapable.subagent_capable() && !unknown.subagent_capable());
        let models = [unknown, incapable, capable];
        let (kept, hidden) = offered(&models, None);
        assert_eq!(kept.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gpt-5"]);
        assert_eq!(hidden, 2);
    }

    /// An agent's `subagentModels` narrows the capable models further, by `provider/id` or by bare id; a reference that
    /// matches no model hides nothing extra.
    #[test]
    fn a_subagent_picker_narrows_to_the_agents_models() {
        let marked = |provider: &str, id: &str| ModelInfo {
            subagent: Some(true),
            ..model(provider, id)
        };
        let models = [marked("anthropic", "claude-sonnet-4"), marked("openai", "gpt-5")];
        let (kept, hidden) = offered(&models, Some(&["openai/gpt-5".to_owned()]));
        assert_eq!(kept.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gpt-5"]);
        assert_eq!(hidden, 1);
        let (bare, hidden) = offered(&models, Some(&["claude-sonnet-4".to_owned()]));
        assert_eq!(
            bare.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["claude-sonnet-4"]
        );
        assert_eq!(hidden, 1);
        assert_eq!(offered(&models, None).1, 0, "no restriction hides nothing");
        // `subagentModels:` with no entry allows no model at all, which is not the same as having no list.
        let (none, hidden) = offered(&models, Some(&[]));
        assert_eq!(none.len(), 0, "an empty list allows no model");
        assert_eq!(hidden, 2);
    }

    #[test]
    fn groups_by_provider_with_favourites_first_and_a_favourites_group_on_top() {
        let models = [
            model("openai", "gpt-5"),
            model("anthropic", "claude-b"),
            model("anthropic", "claude-a"),
        ];
        let groups = groups(&models, None, &["anthropic/claude-b".into()]);
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, [FAVOURITES, "anthropic", "openai"]);
        let ids = |g: &Group<ModelInfo>| g.rows.iter().map(|r| r.value.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&groups[0]), ["claude-b"]);
        assert_eq!(ids(&groups[1]), ["claude-b", "claude-a"]);
        assert!(groups[1].rows[0].favorite && !groups[1].rows[1].favorite);
    }

    #[test]
    fn an_external_provider_s_group_and_footer_are_marked() {
        let mut ext = model("fake", "echo");
        ext.external = true;
        let models = [ext, model("openai", "gpt-5")];
        let groups = groups(&models, None, &["fake/echo".into()]);
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, [FAVOURITES, "fake · external", "openai"]);
        assert!(
            groups[1].rows[0]
                .footer
                .as_deref()
                .is_some_and(|f| f.contains("· external ·"))
        );
        assert!(
            groups[2].rows[0]
                .footer
                .as_deref()
                .is_some_and(|f| !f.contains("external"))
        );
    }

    /// A config nobody touched says nothing about any model: no row carries a mark, none is dimmed, and no model is
    /// offered to a subagent — the mark is opt-in.
    #[test]
    fn a_fresh_config_marks_no_row_and_offers_no_model_to_a_subagent() {
        let models = [model("openai", "gpt-5"), model("anthropic", "claude-sonnet-4")];
        let groups = groups(&models, None, &[]);
        let rows: Vec<&Row<ModelInfo>> = groups.iter().flat_map(|g| &g.rows).collect();
        assert_eq!(
            rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            ["claude-sonnet-4", "gpt-5"]
        );
        assert!(rows.iter().all(|r| !r.dim), "nothing said, nothing dimmed");
        assert!(rows.iter().all(|r| !r.value.subagent_capable()));
        let (kept, hidden) = offered(&models, None);
        assert_eq!((kept.len(), hidden), (0, 2), "no mark, no subagent");
        assert!(rows[0].footer.as_deref().is_some_and(|f| f.contains("sub: off")));
    }

    /// Only `true` draws a marker: `[sub]`. An explicit `false` looks like a model nothing was said about (no `no sub`,
    /// no dimming), since both mean the same thing: no subagent.
    #[test]
    fn only_a_marked_model_draws_a_marker() {
        let mut allowed = model("openai", "gpt-5");
        allowed.subagent = Some(true);
        let mut refused = model("openai", "gpt-4o");
        refused.subagent = Some(false);
        let said_nothing = model("openai", "plain");
        let groups = groups(&[allowed, refused, said_nothing], None, &[]);
        let rows = &groups[0].rows;
        assert_eq!(rows[0].label, "gpt-4o", "no `no sub`");
        assert!(!rows[0].dim, "an unmarked model is not dimmed");
        assert!(rows[0].footer.as_deref().is_some_and(|f| f.contains("sub: off")));
        assert_eq!(rows[1].label, "gpt-5 [sub]");
        assert!(!rows[1].dim);
        assert!(rows[1].footer.as_deref().is_some_and(|f| f.contains("sub: on")));
        assert_eq!(rows[2].label, "plain", "nothing said: no mark at all");
        assert!(!rows[2].dim);
    }

    /// The label carries the subagent mark and the stale mark, so a row says what it is without opening its footer.
    #[test]
    fn the_label_marks_the_staleness_after_the_capability() {
        let mut capable = model("opencode-go", "glm-5.2");
        capable.subagent = Some(true);
        let mut stale = model("opencode-go", "kimi-k2.7-code");
        stale.subagent = Some(true);
        stale.stale = true;
        let mut stale_silent = model("opencode-go", "kimi-k2");
        stale_silent.stale = true;
        let groups = groups(&[capable, stale, stale_silent], None, &[]);
        let rows = &groups[0].rows;
        assert_eq!(rows[0].label, "glm-5.2 [sub]");
        assert_eq!(
            rows[1].label, "kimi-k2 [stale]",
            "stale alone, nothing said about subagents"
        );
        assert_eq!(rows[2].label, "kimi-k2.7-code [sub] [stale]");
        assert!(
            rows[2]
                .footer
                .as_deref()
                .is_some_and(|f| f.contains("stale: models.dev no longer lists it"))
        );
    }

    #[test]
    fn no_favourites_group_without_stars() {
        let models = [model("openai", "gpt-5")];
        let groups = groups(&models, None, &[]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].label, "openai");
    }

    #[test]
    fn only_the_current_model_is_marked_not_its_provider_or_a_namesake() {
        let models = [
            model("openai", "gpt-5"),
            model("openai", "gpt-5-mini"),
            model("openrouter", "gpt-5"),
        ];
        let groups = groups(&models, Some(&models[0]), &[]);
        let marks: Vec<(&str, &str)> = groups
            .iter()
            .flat_map(|g| &g.rows)
            .map(|r| (r.value.provider.as_str(), r.mark.as_str()))
            .collect();
        assert_eq!(marks, [("openai", "●"), ("openai", " "), ("openrouter", " ")]);
    }

    #[test]
    fn the_footer_leaves_out_an_unknown_output_limit() {
        let groups = groups(&[model("openai", "gpt-5")], None, &[]);
        assert_eq!(
            groups[0].rows[0].footer.as_deref(),
            Some("gpt-5 · sub: off · 128k ctx · price unknown")
        );
    }

    #[test]
    fn the_current_model_is_marked_and_the_footer_lists_its_facts() {
        let mut m = model("openai", "gpt-5");
        m.reasoning = true;
        m.vision = true;
        m.max_output = 32_768;
        m.input_price = 1_250_000;
        m.output_price = 10_000_000;
        let groups = groups(std::slice::from_ref(&m), Some(&m), &["openai/gpt-5".into()]);
        let row = &groups[1].rows[0];
        assert_eq!(row.mark, "●");
        assert_eq!(
            row.footer.as_deref(),
            Some("gpt-5 · ★ favorite · sub: off · 128k ctx · 33k out · reasoning · vision · $1.25/$10 per 1M")
        );
        assert_eq!(row.detail, "128k ctx · thinking · $1.25/$10 per 1M");
        assert_eq!(row.columns.as_deref().map(<[String]>::len), Some(3));
    }
}
