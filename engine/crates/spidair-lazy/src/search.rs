//! Ranking of the dormant tools for `tool_search`: BM25 over a tool's name, its description and its parameter names.
//!
//! Only tools the query names well enough are matches: a hit must reach [`Bm25Index::relative_cutoff`] of the best
//! hit's score and [`Bm25Index::min_score`]. BM25 answers any tool that shares one word, so without a cutoff a query
//! like "browser plan ask user" loaded an unrelated MCP server whose long descriptions happened to carry those words.
//! [`ToolIndex::nearest`] still gives the closest tools, for `tool_search` to name when nothing qualifies.
//!
//! The index is offline and deterministic: it is built from the candidate definitions alone (no network, no model, no
//! cache), it tokenizes by a fixed rule, and equal scores are ordered by tool name and then by candidate index, so the
//! same query over the same candidates gives the same list on every run (no map iteration order reaches the result).
//! A tool's name counts [`Bm25Index::name_boost`] times and a parameter name [`Bm25Index::param_boost`] times, so a
//! query word in a name outranks the same word deep in a long description.

use std::collections::BTreeMap;

use serde_json::Value;
use spidair_types::ToolDef;

/// Most matches one search returns.
pub(crate) const MAX_MATCHES: usize = 5;

/// A ranking of tool definitions for a query.
///
/// The registry holds one behind `Arc<dyn ToolIndex>`, so another ranking (a vector backend over an embedding of the
/// same fields, say) can replace BM25 without touching the built-in tools or their callers.
pub trait ToolIndex: Send + Sync {
    /// The indices into `candidates` of the tools `query` names well enough to load, best first, at most
    /// `MAX_MATCHES` (five). A tool that matches nothing, or only far below the best hit, is left out: loading those
    /// spent the request's tools on names the query never asked for.
    fn rank(&self, query: &str, candidates: &[ToolDef]) -> Vec<usize>;

    /// The indices into `candidates` of the tools closest to `query`, weak matches included, best first, at most
    /// `MAX_MATCHES` (five): the names `tool_search` offers when [`ToolIndex::rank`] found nothing worth loading.
    fn nearest(&self, query: &str, candidates: &[ToolDef]) -> Vec<usize>;
}

/// BM25 (`k1`, `b`) over weighted fields: a name token counts `name_boost`, a parameter-name token `param_boost`,
/// a description token once. Document length is the weighted token count.
#[derive(Debug, Clone, Copy)]
pub struct Bm25Index {
    /// Term-frequency saturation.
    pub k1: f64,
    /// Length normalization.
    pub b: f64,
    /// Weight of a token of the tool's name.
    pub name_boost: f64,
    /// Weight of a token of a parameter name (a key of any JSON-Schema `properties` object, nested ones included).
    pub param_boost: f64,
    /// How much of the best hit's score another hit needs to be loaded: a query word in a long description scores a
    /// fraction of the same word in a tool's name, and only the name is what the query meant.
    pub relative_cutoff: f64,
    /// The absolute floor, for when the best hit is weak too: a word a long MCP description happens to carry once, or
    /// one every tool carries, scores under it. BM25's idf makes every score smaller as candidates are removed, so a
    /// registry of a few dormant tools can fall under the floor as a whole; `tool_search` then names the nearest tools
    /// instead of loading them (as `spidair-skills` does with its own threshold).
    pub min_score: f64,
}

impl Default for Bm25Index {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: 0.75,
            name_boost: 3.0,
            param_boost: 2.0,
            relative_cutoff: 0.5,
            min_score: 1.0,
        }
    }
}

/// The weighted term counts of one tool, and its weighted length.
struct Doc {
    weights: BTreeMap<String, f64>,
    len: f64,
}

/// A count as `f64`. Counts here are far below 2^32 (tools, terms per tool).
fn as_f64(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

/// The lowercased ASCII-alphanumeric runs of `text` of two or more characters, with their count.
fn tokens(text: &str, weight: f64, into: &mut BTreeMap<String, f64>) -> f64 {
    let mut len = 0.0;
    for token in text
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| token.len() >= 2)
    {
        *into.entry(token.to_owned()).or_insert(0.0) += weight;
        len += weight;
    }
    len
}

/// The keys of every `properties` object of `schema`, the nested ones (under `items` or another `properties`) too.
fn property_names(schema: &Value, out: &mut Vec<String>) {
    let Some(object) = schema.as_object() else {
        return;
    };
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        for (name, subschema) in properties {
            out.push(name.clone());
            property_names(subschema, out);
        }
    }
    match object.get("items") {
        Some(Value::Array(items)) => items.iter().for_each(|item| property_names(item, out)),
        Some(item) => property_names(item, out),
        None => {}
    }
}

impl Bm25Index {
    /// The document of `def`: its name, its description and its parameter names, with their field weights.
    fn doc(&self, def: &ToolDef) -> Doc {
        let mut weights = BTreeMap::new();
        let mut len = tokens(&def.name, self.name_boost, &mut weights);
        len += tokens(&def.description, 1.0, &mut weights);
        let mut params = Vec::new();
        property_names(&def.parameters, &mut params);
        len += tokens(&params.join(" "), self.param_boost, &mut weights);
        Doc { weights, len }
    }

    /// The BM25 score of every candidate that matches `query` at all, best first: ties by tool name and then by
    /// candidate index, so the order never depends on map iteration or on the caller's order.
    fn scored(&self, query: &str, candidates: &[ToolDef]) -> Vec<(usize, f64)> {
        let docs: Vec<Doc> = candidates.iter().map(|def| self.doc(def)).collect();
        let total: f64 = docs.iter().map(|doc| doc.len).sum();
        let average = total / as_f64(docs.len().max(1));
        // Sorted and unique, so the score does not depend on the order of the query's words (floating point addition).
        let mut query_terms = BTreeMap::new();
        tokens(query, 1.0, &mut query_terms);
        let terms: Vec<String> = query_terms.into_keys().collect();
        let mut scored: Vec<(usize, f64)> = docs
            .iter()
            .enumerate()
            .map(|(index, doc)| (index, self.score(doc, &terms, &docs, average)))
            .filter(|(_, score)| *score > 0.0)
            .collect();
        scored.sort_by(|(left_index, left), (right_index, right)| {
            right
                .total_cmp(left)
                .then_with(|| candidates[*left_index].name.cmp(&candidates[*right_index].name))
                .then_with(|| left_index.cmp(right_index))
        });
        scored
    }

    /// The BM25 score of `doc` for the query `terms`, whose document frequencies come from `docs`.
    fn score(&self, doc: &Doc, terms: &[String], docs: &[Doc], average: f64) -> f64 {
        let n = as_f64(docs.len());
        let norm = self.k1 * (1.0 - self.b + self.b * doc.len / average);
        terms
            .iter()
            .filter_map(|term| {
                let weight = *doc.weights.get(term)?;
                let df = as_f64(docs.iter().filter(|d| d.weights.contains_key(term)).count());
                // The positive idf of BM25: a term every tool carries still counts, a rare one counts much more.
                let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
                Some(idf * weight * (self.k1 + 1.0) / (weight + norm))
            })
            .sum()
    }
}

impl ToolIndex for Bm25Index {
    fn rank(&self, query: &str, candidates: &[ToolDef]) -> Vec<usize> {
        let scored = self.scored(query, candidates);
        let Some(best) = scored.first().map(|(_, score)| *score) else {
            return Vec::new();
        };
        let cutoff = (best * self.relative_cutoff).max(self.min_score);
        scored
            .into_iter()
            .filter(|(_, score)| *score >= cutoff)
            .take(MAX_MATCHES)
            .map(|(index, _)| index)
            .collect()
    }

    fn nearest(&self, query: &str, candidates: &[ToolDef]) -> Vec<usize> {
        self.scored(query, candidates)
            .into_iter()
            .take(MAX_MATCHES)
            .map(|(index, _)| index)
            .collect()
    }
}

/// The tools of `candidates` that match `query` well enough to load, best first, ranked by [`Bm25Index::default`].
///
/// The tools themselves instead of their indices, for tests and one-off callers; the registry ranks through its
/// [`ToolIndex`] so that a backend can change.
#[cfg(test)]
pub(crate) fn rank<'a>(query: &str, candidates: &'a [ToolDef]) -> Vec<&'a ToolDef> {
    Bm25Index::default()
        .rank(query, candidates)
        .into_iter()
        .filter_map(|index| candidates.get(index))
        .collect()
}

/// The tools of `candidates` closest to `query`, weak matches included, ranked by [`Bm25Index::default`].
#[cfg(test)]
pub(crate) fn nearest<'a>(query: &str, candidates: &'a [ToolDef]) -> Vec<&'a ToolDef> {
    Bm25Index::default()
        .nearest(query, candidates)
        .into_iter()
        .filter_map(|index| candidates.get(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A tool def with `name`, `description` and the parameter names `params`.
    fn def(name: &str, description: &str, params: &[&str]) -> ToolDef {
        let properties: serde_json::Map<String, Value> = params
            .iter()
            .map(|param| ((*param).to_owned(), json!({"type": "string"})))
            .collect();
        ToolDef {
            name: name.into(),
            description: description.into(),
            parameters: json!({ "type": "object", "properties": properties }),
            ..Default::default()
        }
    }

    /// The web bundle's tools, with the names, descriptions and parameter names of `crates/spidair-search`.
    fn web() -> Vec<ToolDef> {
        vec![
            def(
                "web_search",
                "Search the web in the background. Returns a job receipt at once; the result arrives later as a \
                 message, so keep working meanwhile. Modes: web (titles, URLs, snippets; default), answer (a written \
                 answer from Gemini), repos (GitHub repositories that solve the problem in query).",
                &["query", "mode", "max_results"],
            ),
            def(
                "fetch_content",
                "Fetch web pages (http or https). Give url for one page, or urls (1 to 10) for several; each is \
                 fetched on its own and reported under its own header, and a failure does not stop the others. mode \
                 readable (default): the main content as markdown (HTML is reduced to the article, JSON is \
                 pretty-printed, PDFs become their text). mode raw: the body exactly as received, for source, JSON or \
                 text; binary bodies are refused. Long pages are cut at max_chars; each whole page stays readable \
                 with get_search_content, by its responseId.",
                &["url", "urls", "mode", "max_chars"],
            ),
            def(
                "get_search_content",
                "Read a result stored by web_search or fetch_content, by its responseId. Without findText it returns \
                 the text from offset (chars, default 0) up to limit chars (default and maximum 20000) and says where \
                 to continue. With findText (one string or up to 10) it returns the matching excerpts: exact or \
                 case-insensitive (default) substrings, or fuzzy word matches.",
                &["responseId", "offset", "limit", "findText", "findMode"],
            ),
            def(
                "gemini_answer",
                "Ask Gemini a web question and get a grounded answer with its sources, through the local browser \
                 search. Use it for research that needs current web facts. Slow (up to two minutes); the answer is \
                 cached.",
                &["query", "mode"],
            ),
        ]
    }

    /// The subagent bundle's tools that the engine has, with the `subagent` and `contact_supervisor` definitions of
    /// `crates/spidair-subagents` and the Node-only `bg_wait` beside them.
    fn subagents() -> Vec<ToolDef> {
        vec![
            def(
                "subagent",
                "Delegate work to subagents: separate spidair processes with their own context. Give one task, \
                 parallel tasks or a chain. A spawn or a reply returns at once, and its result arrives later as a message. \
                 action controls runs (list, status, reply, steer, interrupt, stop); reply revives a finished run \
                 from its session.",
                &[
                    "agent", "task", "tasks", "chain", "async", "cwd", "model", "worktree", "action", "id", "message",
                ],
            ),
            def(
                "bg_wait",
                "Wait for a background job to finish; its result arrives as a message.",
                &["id", "timeout"],
            ),
            def(
                "contact_supervisor",
                "Contact your supervisor: need_decision or interview_request when blocked (then end your turn and \
                 wait), or a progress update.",
                &["reason", "message", "interview"],
            ),
        ]
    }

    fn ranked(query: &str, defs: &[ToolDef]) -> Vec<String> {
        rank(query, defs).iter().map(|d| d.name.clone()).collect()
    }

    fn nearest_names(query: &str, defs: &[ToolDef]) -> Vec<String> {
        nearest(query, defs).iter().map(|d| d.name.clone()).collect()
    }

    /// An MCP server's tools with long descriptions, shaped like Kitbash's: the words a query happens to share with
    /// them sit deep inside a paragraph, and no name carries them. The reported failure was `tool_search` on "browser
    /// plan ask user" loading these.
    fn kitbash() -> Vec<ToolDef> {
        vec![
            def(
                "kitbash",
                "STEP 1 OF 2. Start here when the user describes something they want to build and you need to know \
                 which parts already exist as open-source repos, which are worth reading and adapting, and which they \
                 should just write themselves. This tool returns a RUBRIC, a set of instructions for you to follow: it \
                 does not return an answer and it looks nothing up. You do the decomposition and the repo recall \
                 yourself. MANDATORY: after you produce your slate of components and candidate repos you must call \
                 kitbash_verify with it before showing anything to the user, because your recall of GitHub repo names \
                 is unreliable and a meaningful fraction of the repos you are about to name do not exist. Do not \
                 summarize or answer from this tool's output alone: it is an instruction set for you, not a \
                 deliverable for the user.",
                &["idea", "stack", "target_license"],
            ),
            def(
                "kitbash_verify",
                "STEP 2 OF 2, AND IT IS NOT OPTIONAL. Fact-checks a slate of components and candidate repos against \
                 the live GitHub API, then returns the finished report for the user. Call this immediately after you \
                 followed the rubric of the kitbash tool and assembled your components. It resolves every owner/name \
                 you propose, drops the ones that do not exist, flags archived, unlicensed and abandoned repos, warns \
                 when a borrow is proposed on a repo nobody has touched in years, ranks the survivors and renders the \
                 report. The response has two parts: markdown to show the user, and a JSON object the agent reads.",
                &["idea", "stack", "target_license", "components"],
            ),
        ]
    }

    /// The tools a "browser plan ask user" search should find (a plan and an ask tool) with Kitbash's two beside them:
    /// the sets the report's query chose between.
    fn with_kitbash() -> Vec<ToolDef> {
        let mut defs = vec![
            def(
                "propose_plan",
                "Propose a plan for the work and ask the user whether to go ahead.",
                &["plan"],
            ),
            def(
                "ask_user_question",
                "Ask the user a question with a small questionnaire; the user answers in the terminal.",
                &["questions"],
            ),
            def("fetch_content", "Fetch a web page and read it.", &["url"]),
        ];
        defs.extend(kitbash());
        defs
    }

    /// What a session's `tool_search` chooses from: every bundle's tools that no prompt has loaded, which in practice
    /// is tens of tools. The fixtures small enough for one test are too small for the score floor, since BM25's idf
    /// falls with the number of candidates.
    fn session() -> Vec<ToolDef> {
        let mut defs = with_kitbash();
        defs.extend(web());
        defs.extend(subagents());
        defs.push(def(
            "describe_image",
            "Describe an image file with the vision model: give the path, get a description.",
            &["path"],
        ));
        defs.push(def(
            "mcp",
            "Call a tool of an MCP server.",
            &["server", "tool", "arguments"],
        ));
        defs
    }

    #[test]
    fn a_word_deep_in_a_long_description_is_not_loaded() {
        // The reported failure: "browser plan ask user" loaded the Kitbash MCP tools, whose descriptions share only
        // the word "user" with it, once each, far inside a paragraph.
        let hits = ranked("browser plan ask user", &with_kitbash());
        assert_eq!(hits, ["propose_plan", "ask_user_question"], "{hits:?}");
        let near = nearest_names("browser plan ask user", &with_kitbash());
        assert!(
            near.contains(&"kitbash".to_owned()) && near.contains(&"kitbash_verify".to_owned()),
            "the nearest names stay available to be offered: {near:?}"
        );
    }

    #[test]
    fn nothing_but_weak_matches_loads_nothing() {
        // With only the MCP server's tools dormant, no word of the query names one of them: the best hit is a weak
        // one, so the floor rejects it (a cutoff relative to the best hit alone would keep it).
        assert_eq!(ranked("browser plan ask user", &kitbash()), Vec::<String>::new());
        assert_eq!(
            nearest_names("browser plan ask user", &kitbash()),
            ["kitbash", "kitbash_verify"],
            "best first"
        );
    }

    #[test]
    fn a_word_the_tool_is_about_still_loads_it() {
        // The same descriptions, asked for what they are about, are loaded: the cutoffs are a threshold, not a filter
        // on where in the tool the word is.
        let defs = session();
        let rubric = ranked("rubric", &defs);
        assert_eq!(rubric, ["kitbash_verify", "kitbash"], "{rubric:?}");
        assert_eq!(ranked("kitbash", &defs), ["kitbash_verify", "kitbash"]);
        assert_eq!(
            ranked("candidate repos github", &defs).first().map(String::as_str),
            Some("kitbash_verify")
        );
    }

    #[test]
    fn a_name_match_outranks_a_description_match() {
        assert_eq!(
            nearest_names("web", &web()).first().map(String::as_str),
            Some("web_search")
        );
        assert_eq!(
            nearest_names("subagent", &subagents()),
            ["subagent"],
            "`subagents`, in the subagent description, is another token than `subagent`"
        );
        assert_eq!(
            nearest_names("supervisor", &subagents()),
            ["contact_supervisor"],
            "the name of contact_supervisor is the only one that carries the word"
        );
    }

    #[test]
    fn a_parameter_name_counts_as_well() {
        let defs = web();
        let hits = ranked("findtext", &defs);
        assert_eq!(hits, ["get_search_content"], "{hits:?}");
        let hits = ranked("max_results", &defs);
        assert_eq!(hits.first().map(String::as_str), Some("web_search"), "{hits:?}");
    }

    #[test]
    fn the_same_query_gives_the_same_order_every_time() {
        let defs = web();
        let first = nearest_names("search the web", &defs);
        assert!(first.len() > 1, "{first:?}");
        for _ in 0..5 {
            assert_eq!(nearest_names("search the web", &defs), first);
        }
        // Ties of score fall back on the tool name, so the order of the candidates does not leak into the result.
        let mut reversed = defs.clone();
        reversed.reverse();
        let mut forwards: Vec<String> = nearest_names("web search content", &defs);
        let back: Vec<String> = nearest_names("web search content", &reversed);
        forwards.sort_unstable();
        let mut back_sorted = back;
        back_sorted.sort_unstable();
        assert_eq!(forwards, back_sorted);
        // Two tools that score the same: the name decides, not the place in the list.
        let tied = [
            def("beta_tool", "Shared words.", &[]),
            def("alpha_tool", "Shared words.", &[]),
        ];
        assert_eq!(nearest_names("shared", &tied), ["alpha_tool", "beta_tool"]);
    }

    #[test]
    fn no_match_and_one_letter_words_give_nothing() {
        let defs = web();
        assert_eq!(ranked("zzzz", &defs), Vec::<String>::new());
        assert_eq!(
            ranked("a i o", &defs),
            Vec::<String>::new(),
            "tokens under two characters are ignored"
        );
        assert_eq!(ranked("web", &[]), Vec::<String>::new());
    }

    #[test]
    fn at_most_max_matches_are_returned() {
        let defs: Vec<ToolDef> = (0..8)
            .map(|i| def(&format!("tool_{i}"), "A tool that does work.", &["query"]))
            .collect();
        let hits = Bm25Index::default().nearest("tool", &defs);
        assert_eq!(hits.len(), MAX_MATCHES);
        assert!(hits.iter().all(|index| *index < defs.len()));
        // Every tool carries the word, so no score clears the floor: the cap holds for the loaded list too.
        assert!(rank("tool", &defs).len() < MAX_MATCHES);
        // Among many tools that do not carry the word, all eight clear the floor, and the cap holds for them too.
        let mut many = defs;
        many.extend((0..20).map(|i| def(&format!("other_{i}"), "Something else.", &["path"])));
        assert_eq!(rank("tool", &many).len(), MAX_MATCHES);
    }

    #[test]
    fn nested_property_names_are_read() {
        let nested = ToolDef {
            name: "runner".into(),
            description: String::new(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tasks": {"type": "array", "items": {"type": "object", "properties": {"worktree": {"type": "boolean"}}}}
                }
            }),
            ..Default::default()
        };
        let mut names = Vec::new();
        property_names(&nested.parameters, &mut names);
        names.sort_unstable();
        assert_eq!(names, ["tasks", "worktree"]);
        let defs = vec![nested, def("reader", "Read a file.", &["path"])];
        assert_eq!(nearest_names("worktree", &defs), ["runner"]);
    }

    #[test]
    fn the_cutoffs_are_the_defaults_and_configurable() {
        let index = Bm25Index::default();
        assert!((index.relative_cutoff - 0.5).abs() < f64::EPSILON);
        assert!((index.min_score - 1.0).abs() < f64::EPSILON);
        // Without them the weak hit is loaded: the cutoffs are the index's, not the search tool's.
        let loose = Bm25Index {
            relative_cutoff: 0.0,
            min_score: 0.0,
            ..Bm25Index::default()
        };
        let defs = with_kitbash();
        let names =
            |indices: Vec<usize>| -> Vec<String> { indices.into_iter().map(|i| defs[i].name.clone()).collect() };
        assert!(names(loose.rank("browser plan ask user", &defs)).contains(&"kitbash".to_owned()));
        assert!(!names(index.rank("browser plan ask user", &defs)).contains(&"kitbash".to_owned()));
    }

    #[test]
    fn the_boosts_are_the_defaults_and_configurable() {
        let index = Bm25Index::default();
        assert!((index.k1 - 1.2).abs() < f64::EPSILON);
        assert!((index.b - 0.75).abs() < f64::EPSILON);
        assert!((index.name_boost - 3.0).abs() < f64::EPSILON);
        assert!((index.param_boost - 2.0).abs() < f64::EPSILON);
        assert!((index.relative_cutoff - 0.5).abs() < f64::EPSILON);
        assert!((index.min_score - 1.0).abs() < f64::EPSILON);
        // Without the name boost the description of web_search still wins: the index is a knob, not a hard-coded one.
        let plain = Bm25Index {
            name_boost: 1.0,
            ..Bm25Index::default()
        };
        let defs = web();
        let indices = plain.nearest("web", &defs);
        assert_eq!(indices.first().map(|i| defs[*i].name.as_str()), Some("web_search"));
        // Here the boost decides: one word in the name, counted three times, beats two in the description.
        let pair = [def("zeta", "alpha alpha", &[]), def("alpha", "other words", &[])];
        assert_eq!(index.nearest("alpha", &pair), [1, 0]);
        assert_eq!(plain.nearest("alpha", &pair), [0, 1]);
    }

    #[test]
    fn tokens_weigh_every_occurrence_and_return_the_weighted_length() {
        let mut into = BTreeMap::new();
        // `b` is one character and is dropped: three tokens of weight 2.
        let len = tokens("Alpha alpha, b beta", 2.0, &mut into);
        assert!((len - 6.0).abs() < f64::EPSILON, "{len}");
        assert_eq!(into.get("alpha"), Some(&4.0));
        assert_eq!(into.get("beta"), Some(&2.0));
        assert_eq!(into.len(), 2);
    }

    #[test]
    fn the_idf_is_the_positive_bm25_form_of_the_document_frequency() {
        // Four documents of the average length, two of them with the term at weight 1: idf = ln(1 + (4 - 2 + 0.5) /
        // (2 + 0.5)) = ln 2. The norm is k1 at the average length, so the score is the idf itself.
        let doc = |has_term: bool| Doc {
            weights: if has_term {
                BTreeMap::from([("alpha".to_owned(), 1.0)])
            } else {
                BTreeMap::new()
            },
            len: 1.0,
        };
        let docs = vec![doc(true), doc(true), doc(false), doc(false)];
        let terms = vec!["alpha".to_owned()];
        let score = Bm25Index::default().score(&docs[0], &terms, &docs, 1.0);
        assert!((score - 2f64.ln()).abs() < 1e-12, "{score}");
    }
}
