//! What a run and a session have left once children are counted: an earlier run's children are not this run's, and a
//! session limit bounds what a child may be given.

use std::sync::{Arc, Mutex, PoisonError};

use spidair_agent::LifecycleHook;
use spidair_budget::{Budget, BudgetHook, Commitment, Commitments, Limits, Notifier};
use spidair_types::{ModelCost, Usage};

/// What the children have committed and what they have spent of it, set by the test.
type Children = Arc<Mutex<(Commitment, Commitment)>>;

fn now(children: &Children) -> std::sync::MutexGuard<'_, (Commitment, Commitment)> {
    children.lock().unwrap_or_else(PoisonError::into_inner)
}

fn of(tokens: u64, cost_usd: f64) -> Commitment {
    Commitment { tokens, cost_usd }
}

fn limits(tokens: u64, cost_usd: f64) -> Limits {
    Limits {
        max_turns: None,
        max_tokens: Some(tokens),
        max_cost_usd: Some(cost_usd),
    }
}

/// A hook with `run` and `session` limits whose children have committed `.0` and spent `.1` of it.
fn hook(run: Limits, session: Limits) -> (BudgetHook, Children) {
    let children = Children::default();
    let commitments = Commitments::default();
    let read = Arc::clone(&children);
    commitments.set(move || now(&read).0);
    let read = Arc::clone(&children);
    commitments.set_spent(move || now(&read).1);
    let notifier: Notifier = Arc::new(|_| {});
    let hook = BudgetHook::new(run, session, None, notifier).with_commitments(commitments);
    (hook, children)
}

#[test]
fn a_new_prompt_does_not_pay_for_the_children_of_the_one_before() {
    let (hook, children) = hook(limits(100_000, 10.0), Limits::NONE);
    hook.prompt_submit("one").unwrap();
    *now(&children) = (of(80_000, 8.0), of(80_000, 8.0));
    assert_eq!(hook.remaining(), limits(20_000, 2.0), "the child of this prompt counts");

    hook.prompt_submit("two").unwrap();
    assert_eq!(hook.remaining(), limits(100_000, 10.0), "it is paid for");
    assert!(hook.before_turn(0).is_ok());

    // A run that is still open holds its allocation beyond what was spent before.
    now(&children).0 = of(170_000, 17.0);
    assert_eq!(hook.remaining(), limits(10_000, 1.0));
    now(&children).0 = of(180_000, 8.0);
    assert_eq!(
        hook.before_turn(0).unwrap_err(),
        "run budget exceeded: tokens 100000/100000, the run is stopped"
    );
    now(&children).0 = of(80_000, 18.0);
    let refused = hook.before_turn(0).unwrap_err();
    assert!(refused.starts_with("run budget exceeded: cost"), "{refused}");
}

#[test]
fn the_session_scope_still_counts_every_child() {
    let (hook, children) = hook(Limits::NONE, limits(100_000, 10.0));
    *now(&children) = (of(100_000, 1.0), of(100_000, 1.0));
    hook.prompt_submit("one").unwrap();
    let refused = hook.before_turn(0).unwrap_err();
    assert!(refused.starts_with("session budget exceeded: tokens"), "{refused}");
}

#[test]
fn a_child_gets_the_smaller_of_what_the_run_and_the_session_leave() {
    let (only_session, children) = hook(Limits::NONE, limits(100, 4.0));
    assert_eq!(only_session.remaining(), limits(100, 4.0));
    *now(&children) = (of(40, 1.0), of(40, 1.0));
    only_session.prompt_submit("one").unwrap();
    assert_eq!(only_session.remaining(), limits(60, 3.0), "the session counts it still");

    let session = Limits {
        max_turns: Some(7),
        ..limits(100, 9.0)
    };
    let run = Limits {
        max_turns: Some(9),
        ..limits(200, 4.0)
    };
    let (both, _) = hook(run, session);
    assert_eq!(
        both.remaining(),
        Limits {
            max_turns: Some(7),
            ..limits(100, 4.0)
        }
    );
}

/// What the process spent itself counts on every axis, beside its children, in both scopes.
#[test]
fn what_is_left_counts_the_own_turns_and_the_children() {
    let price = ModelCost {
        input: 2.0,
        ..ModelCost::default()
    };
    let usage = Usage {
        input: 500_000,
        ..Usage::default()
    };
    let limits = Limits {
        max_turns: Some(5),
        ..limits(1_000_000, 10.0)
    };
    let mut budget = Budget::new();
    budget.on_turn(&usage, Some(&price), &limits, &limits);
    let left = Limits {
        max_turns: Some(4),
        max_tokens: Some(400_000),
        max_cost_usd: Some(7.0),
    };
    assert_eq!(budget.remaining_with(&limits, &of(100_000, 2.0)), left);
    assert_eq!(budget.session_remaining_with(&limits, &of(100_000, 2.0)), left);
}
