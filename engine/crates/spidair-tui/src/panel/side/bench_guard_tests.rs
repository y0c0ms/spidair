//! The side tabs' bench coverage guard: every registered side view has a fixture in `perf_tests.rs` (which only the
//! `tab-bench` feature builds, so the guard lives here, in every test build).

use crate::app::App;
use crate::panel::side::SideView;
use crate::panel::side::homelab::HomelabView;
use crate::theme::Theme;

/// The tabs the render bench covers (`perf_tests.rs`), in the strip's order: the built-ins, then Homelab (registered when
/// it is enabled). The Browser tab is opt-in (`panel.browserTab`), so the default bench leaves it out; its fixture stays
/// in `perf_tests.rs` for a run that enables it. The guard below checks this list against the views the app registers.
pub(crate) const BENCH_TABS: [&str; 9] = [
    "agents", "diagrams", "files", "git", "notes", "todo", "jobs", "inbox", "homelab",
];

/// Every registered side view has a bench fixture, and no fixture is left for a view that is gone.
#[test]
fn every_registered_side_view_has_a_bench_fixture() {
    let app = App::new(Theme::default());
    let mut registered = app.side_view_ids();
    // Homelab is registered when it is enabled (`App::with_homelab`), so it is not in the app's list.
    registered.push(HomelabView::new(None, "").id());
    registered.sort_unstable();
    let mut bench: Vec<&str> = BENCH_TABS.to_vec();
    bench.sort_unstable();
    assert_eq!(
        registered, bench,
        "tools/tab-perf.py and perf_tests.rs cover every registered tab"
    );
}
