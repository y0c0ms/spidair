//! The `/loop` continuation engine, shared with the away extension: the bound, the `--until`/`--while` verdict, the
//! unchanged-progress rule, and the one decide-after-yield function.
//!
//! Why a crate: away's decisions are `pub(crate)` in `ext-away`, the host must not depend on an extension crate, and
//! `ext-away` must not depend on the host. The rules both need sit here instead, pure logic and no I/O: the caller
//! runs the condition command and hands the engine its exit facts, reads its own todo list, and owns the wording of
//! the text a continuation submits ([`Facts::next`]). The engine owns *whether* and *when*, the caller owns *what*.
//!
//! A `/loop` run therefore looks like this:
//!
//! 1. Parse the arguments once with [`parse()`]; it gives the typed [`Limit`] (start it at the current clock with
//!    [`Limit::start`]), the [`Condition`], and the inline prompt (or [`LOOP_PROMPT`] for a bare `/loop`).
//! 2. Build one [`Engine`] per loop and keep it (paused loops keep their state).
//! 3. Each time the run yields: evaluate the condition command, if the loop has one, into a [`ConditionRun`] and
//!    [`evaluate`](condition::evaluate) it; then call [`Engine::decide_after_yield`] with the [`Facts`] of this round.
//! 4. Act on the [`Decision`]: submit the text and run again ([`Decision::Continue`]), let the run end and wait for
//!    something outside to wake the agent ([`Decision::Wait`]), or end loop mode and show the notice
//!    ([`Decision::Stop`], whose text already says what happened and that loop mode is off).
//!
//! The footer shows [`Engine::label`] (`3/10`, `4m left`) and [`Condition::label`] (`until cargo test`) while the loop
//! runs. [`Settings`] carries omp's `loop.mode` and `loop.conditionTimeoutMs`.
//!
//! ```
//! use spidair_loop::{Decision, Engine, Facts, Limit};
//!
//! let mut engine = Engine::new(Some(Limit::Iterations(2).start(0.0)));
//! let facts = Facts {
//!     aborted: false,
//!     paused: false,
//!     plan: None,
//!     condition: None,
//!     fingerprint: "",
//!     next: "keep going".to_owned(),
//! };
//! assert!(matches!(engine.decide_after_yield(facts, 0.0), Decision::Continue(_)));
//! assert_eq!(engine.label(0.0).as_deref(), Some("1/2"));
//! ```

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod condition;
pub mod decide;
pub mod limit;
pub mod parse;
pub mod settings;
pub mod stall;

/// The footer status key the away extension sets its line under. A non-empty line there means away mode is on, and the
/// `/loop` driver stands aside while it is: the one contract between the two users of this engine, defined once here
/// so neither side can rename it alone.
pub const AWAY_STATUS: &str = "spidair-away";

pub use condition::{Condition, ConditionRun, Verdict};
pub use decide::{Cause, Decision, Engine, Facts, Stop};
pub use limit::{Bound, Limit};
pub use parse::{LoopArgs, USAGE, parse};
pub use settings::{Mode, Settings};
pub use stall::{MAX_UNCHANGED_ROUNDS, StallTracker};

/// The prompt bare `/loop` submits, and the one each round re-submits when the operator gave no prompt of their own:
/// keep working on the current task, and ask the operator when it is not clear what to loop on (unlike away, a loop
/// may ask: the operator is there).
pub const LOOP_PROMPT: &str = "Keep working on the current task: the open todo items and my last request. Pick the \
     next step and do it, and keep the todo list current. If it is not clear what to keep looping on, ask me with \
     ask_user_question.";
