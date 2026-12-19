//! The side tabs' bench coverage guard: every registered side view has a fixture in `perf_tests.rs` (which only the
//! `tab-bench` feature builds, so the guard lives here, in every test build).

use crate::app::App;
use crate::theme::Theme;

/// The tabs the render bench covers (`perf_tests.rs`), in the strip's order: the built-ins, Settings last. The Browser tab
/// is opt-in (`panel.browserTab`), so the default bench leaves it out; its fixture stays in `perf_tests.rs` for a run that
/// enables it. An extension's tab is not here: it is benched by its own crate. The guard below checks this list against
/// the views the app registers.
pub(crate) const BENCH_TABS: [&str; 9] = [
    "agents", "diagrams", "files", "git", "notes", "todo", "jobs", "inbox", "settings",
];

/// Every registered side view has a bench fixture, and no fixture is left for a view that is gone.
#[test]
fn every_registered_side_view_has_a_bench_fixture() {
    let app = App::new(Theme::default());
    let mut registered = app.side_view_ids();
    registered.sort_unstable();
    let mut bench: Vec<&str> = BENCH_TABS.to_vec();
    bench.sort_unstable();
    assert_eq!(
        registered, bench,
        "tools/tab-perf.py and perf_tests.rs cover every registered tab"
    );
}
