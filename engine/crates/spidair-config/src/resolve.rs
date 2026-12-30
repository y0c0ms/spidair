//! Model matching as Pi's `model-resolver.js`: `provider/id`, exact ids, then fuzzy parts of ids and names,
//! credentials breaking ties between providers; and the model a new session starts with.

use spidair_types::{Error, Model, Result, ThinkingLevel};

use super::Settings;

/// Pi's `defaultModelPerProvider`, for the providers this engine knows.
const DEFAULT_MODEL_PER_PROVIDER: [(&str, &str); 1] = [("anthropic", "claude-opus-5-5")];

enum Found<'a> {
    One(&'a Model, Option<ThinkingLevel>),
    Ambiguous(Vec<&'a Model>),
    None,
}

type Usable<'u> = &'u dyn Fn(&str) -> bool;

/// The model `pattern` names, with the thinking level of a `:level` suffix (Pi's `resolveCliModel`, strict).
pub(super) fn by_pattern<'a>(
    pattern: &str,
    models: &'a [Model],
    usable: Usable<'_>,
) -> Result<(&'a Model, Option<ThinkingLevel>)> {
    let all: Vec<&Model> = models.iter().collect();
    match resolve_text(pattern.trim(), &all, usable) {
        Found::One(m, level) => Ok((m, level)),
        Found::Ambiguous(c) => Err(Error::Config(format!(
            "model {pattern:?} is ambiguous across providers: {}; use provider/model",
            names(&c)
        ))),
        Found::None => Err(Error::Config(format!("model {pattern:?} not found"))),
    }
}

/// The model of a new session (Pi's `buildSessionOptions` + `findInitialModel`): the saved default when it is
/// among the enabled models, else the first enabled model; without enabled models the saved default; else the
/// provider default or first of the models with credentials.
pub(super) fn initial<'a>(settings: &Settings, available: &[&'a Model]) -> Result<(&'a Model, Option<ThinkingLevel>)> {
    let saved = match (&settings.default_provider, &settings.default_model) {
        (Some(p), Some(id)) => available.iter().copied().find(|m| &m.provider == p && &m.id == id),
        _ => None,
    };
    let scoped = scope(&settings.enabled_models, available);
    if let Some(first) = scoped.first() {
        let pick = saved
            .and_then(|s| scoped.iter().find(|(m, _)| std::ptr::eq(*m, s)))
            .unwrap_or(first);
        return Ok(*pick);
    }
    if let Some(m) = saved {
        return Ok((m, None));
    }
    first_choice(available).map(|m| (m, None)).ok_or_else(|| {
        Error::Config(
            "no model has credentials, and spidair needs one to start. Set the API key of a provider and start again, \
             for example: ANTHROPIC_API_KEY=... spidair. More sign-ins are under /login once it runs"
                .into(),
        )
    })
}

/// The provider default, or the first of `models`.
pub(super) fn first_choice<'a>(models: &[&'a Model]) -> Option<&'a Model> {
    DEFAULT_MODEL_PER_PROVIDER
        .iter()
        .find_map(|(p, id)| models.iter().find(|m| m.provider == *p && m.id == *id))
        .or_else(|| models.first())
        .copied()
}

/// Pi's `resolveModelScopeFromModels`: each pattern adds its matches (all of them when ambiguous).
fn scope<'a>(patterns: &[String], models: &[&'a Model]) -> Vec<(&'a Model, Option<ThinkingLevel>)> {
    let mut out: Vec<(&Model, Option<ThinkingLevel>)> = Vec::new();
    for pattern in patterns {
        let found: Vec<(&Model, Option<ThinkingLevel>)> = if pattern.contains(['*', '?']) {
            let (glob, level) = split_thinking(pattern).unwrap_or((pattern, None));
            let glob = glob.to_lowercase();
            models
                .iter()
                .filter(|m| {
                    wildcard(&glob, &format!("{}/{}", m.provider, m.id).to_lowercase())
                        || wildcard(&glob, &m.id.to_lowercase())
                })
                .map(|m| (*m, level))
                .collect()
        } else {
            match resolve_text(pattern, models, &|_| true) {
                Found::One(m, level) => vec![(m, level)],
                Found::Ambiguous(c) => c.into_iter().map(|m| (m, None)).collect(),
                Found::None => Vec::new(),
            }
        };
        for (m, level) in found {
            if !out.iter().any(|(o, _)| std::ptr::eq(*o, m)) {
                out.push((m, level));
            }
        }
    }
    out
}

/// Pi's `configuredEnabledIds`: the `provider/id` of each model the `enabledModels` patterns name among `models`, in
/// pattern order, then the patterns that match no model (kept as written, so saving the list keeps them). Empty when
/// there are no patterns.
pub fn enabled_ids(patterns: &[String], models: &[&Model]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for (m, _) in scope(patterns, models) {
        let id = format!("{}/{}", m.provider, m.id);
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for pattern in patterns {
        if scope(std::slice::from_ref(pattern), models).is_empty() && !ids.contains(pattern) {
            ids.push(pattern.clone());
        }
    }
    ids
}

/// `*` and `?` glob (minimatch without path semantics, enough for model patterns).
fn wildcard(glob: &str, text: &str) -> bool {
    let (g, t): (Vec<char>, Vec<char>) = (glob.chars().collect(), text.chars().collect());
    let (mut gi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if gi < g.len() && (g[gi] == '?' || g[gi] == t[ti]) {
            gi += 1;
            ti += 1;
        } else if gi < g.len() && g[gi] == '*' {
            star = Some(gi);
            mark = ti;
            gi += 1;
        } else if let Some(s) = star {
            gi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    g[gi..].iter().all(|c| *c == '*')
}

fn names(models: &[&Model]) -> String {
    let mut names: Vec<String> = models.iter().map(|m| format!("{}/{}", m.provider, m.id)).collect();
    names.sort();
    names.join(", ")
}

fn resolve_text<'a>(text: &str, pool: &[&'a Model], usable: Usable<'_>) -> Found<'a> {
    if let Some(found) = select_reference(text, pool, usable) {
        return found;
    }
    let fuzzy = fuzzy_matches(text, pool);
    if let Some(found) = select_fuzzy(&fuzzy, usable) {
        return found;
    }
    match split_thinking(text) {
        Some((base, level)) => match resolve_text(base, pool, usable) {
            Found::One(m, _) => Found::One(m, level),
            other => other,
        },
        None => Found::None,
    }
}

/// `text` without a valid `:level` suffix, and the level.
fn split_thinking(text: &str) -> Option<(&str, Option<ThinkingLevel>)> {
    let (base, suffix) = text.rsplit_once(':')?;
    suffix.parse().ok().map(|level| (base, Some(level)))
}

/// The longest provider `p` with `text` = `p/rest` (case-insensitive), and `rest`.
fn split_provider<'t>(text: &'t str, pool: &[&Model]) -> Option<(String, &'t str)> {
    let lower = text.to_ascii_lowercase();
    let mut best: Option<(String, &str)> = None;
    for m in pool {
        let prefix = m.provider.trim().to_ascii_lowercase();
        if prefix.is_empty() || best.as_ref().is_some_and(|(p, _)| p.len() >= m.provider.len()) {
            continue;
        }
        let Some(slash) = lower
            .get(prefix.len()..)
            .and_then(|r| r.find('/'))
            .map(|i| i + prefix.len())
        else {
            continue;
        };
        let rest = text[slash + 1..].trim();
        if lower[..slash].trim() == prefix && !rest.is_empty() {
            best = Some((m.provider.clone(), rest));
        }
    }
    best
}

fn select_reference<'a>(text: &str, pool: &[&'a Model], usable: Usable<'_>) -> Option<Found<'a>> {
    let lower = text.to_lowercase();
    let raw: Vec<&Model> = pool.iter().copied().filter(|m| m.id.to_lowercase() == lower).collect();
    let named = split_provider(text, pool).and_then(|(provider, rest)| {
        let own: Vec<&Model> = pool.iter().copied().filter(|m| m.provider == provider).collect();
        let rest_lower = rest.to_lowercase();
        own.iter()
            .copied()
            .find(|m| m.id.to_lowercase() == rest_lower)
            .or_else(|| raw.iter().copied().find(|m| m.provider == provider))
            .or_else(|| best_fuzzy(&fuzzy_matches(rest, &own)))
    });
    let others: Vec<&Model> = raw
        .into_iter()
        .filter(|m| !named.is_some_and(|n| std::ptr::eq(*m, n)))
        .collect();
    let candidates: Vec<&Model> = named.into_iter().chain(others.iter().copied()).collect();
    let first = *candidates.first()?;
    if candidates.iter().all(|m| m.provider == first.provider) {
        return Some(Found::One(first, None));
    }
    if let Some(n) = named.filter(|n| usable(&n.provider)) {
        return Some(Found::One(n, None));
    }
    let usable_others: Vec<&Model> = others.iter().copied().filter(|m| usable(&m.provider)).collect();
    match (usable_others.as_slice(), named) {
        ([one], _) => Some(Found::One(one, None)),
        ([], Some(n)) => Some(Found::One(n, None)),
        _ => Some(Found::Ambiguous(candidates)),
    }
}

fn fuzzy_matches<'a>(text: &str, pool: &[&'a Model]) -> Vec<&'a Model> {
    let lower = text.to_lowercase();
    pool.iter()
        .copied()
        .filter(|m| m.id.to_lowercase().contains(&lower) || m.name.to_lowercase().contains(&lower))
        .collect()
}

fn select_fuzzy<'a>(matches: &[&'a Model], usable: Usable<'_>) -> Option<Found<'a>> {
    let first = matches.first()?;
    let multi = matches.iter().any(|m| m.provider != first.provider);
    let usable_matches: Vec<&Model> = if multi {
        matches.iter().copied().filter(|m| usable(&m.provider)).collect()
    } else {
        Vec::new()
    };
    let pool = if usable_matches.is_empty() {
        matches
    } else {
        &usable_matches
    };
    let best = best_fuzzy(pool)?;
    let tied: Vec<&Model> = pool.iter().copied().filter(|m| m.id == best.id).collect();
    if tied.iter().all(|m| m.provider == best.provider) {
        Some(Found::One(best, None))
    } else {
        Some(Found::Ambiguous(tied))
    }
}

/// Aliases (`claude-sonnet-4-5`) before dated ids (`claude-sonnet-4-5-20250929`), then the highest id.
fn best_fuzzy<'a>(matches: &[&'a Model]) -> Option<&'a Model> {
    let is_alias = |id: &str| {
        id.ends_with("-latest")
            || !id
                .rsplit_once('-')
                .is_some_and(|(_, d)| d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()))
    };
    let aliases: Vec<&Model> = matches.iter().copied().filter(|m| is_alias(&m.id)).collect();
    let pool = if aliases.is_empty() { matches } else { &aliases };
    pool.iter().copied().max_by(|a, b| a.id.cmp(&b.id))
}
