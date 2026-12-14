use super::*;

use std::{
    cell::{Cell, RefCell},
    time::Duration,
};

fn setup() -> (Runtime, OwnerHandle) {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    (runtime, root)
}

fn effect(
    runtime: &Runtime,
    owner: OwnerHandle,
    callback: impl FnMut(&Runtime) -> Result<(), RuntimeError> + 'static,
) -> EffectHandle {
    runtime
        .with_owner(owner, |runtime| runtime.effect(callback))
        .unwrap()
}

fn signal(runtime: &Runtime, owner: OwnerHandle, value: i32) -> Signal<i32> {
    runtime
        .with_owner(owner, |runtime| runtime.signal(value))
        .unwrap()
}

fn flush(runtime: &Runtime) -> FlushReport {
    runtime.flush(FlushOptions::default()).unwrap()
}

#[test]
fn owner_depth_then_creation_sequence_order_not_enqueue_order() {
    let (runtime, root) = setup();
    let child = runtime.create_owner(root).unwrap();
    let log = Rc::new(RefCell::new(Vec::new()));
    let a = signal(&runtime, root, 0);
    let b = signal(&runtime, root, 0);
    for (owner, label, input) in [(child, 1, a), (root, 2, a), (root, 3, b)] {
        let log = log.clone();
        effect(&runtime, owner, move |runtime| {
            input.try_get_copy(runtime)?;
            log.borrow_mut().push(label);
            Ok(())
        });
    }
    flush(&runtime);
    assert_eq!(*log.borrow(), [2, 3, 1]);
    log.borrow_mut().clear();
    b.try_set(&runtime, 1).unwrap();
    a.try_set(&runtime, 1).unwrap();
    flush(&runtime);
    assert_eq!(*log.borrow(), [2, 3, 1]);
    check_queue(&runtime);
}

#[test]
fn waiting_current_absorbs_writes_and_processed_effect_enters_next_round() {
    let (runtime, root) = setup();
    let trigger = signal(&runtime, root, 0);
    let input = signal(&runtime, root, 0);
    let log = Rc::new(RefCell::new(Vec::new()));
    let captured = log.clone();
    effect(&runtime, root, move |runtime| {
        captured.borrow_mut().push(input.try_get_copy(runtime)?);
        Ok(())
    });
    effect(&runtime, root, move |runtime| {
        if trigger.try_get_copy(runtime)? != 0 {
            input.try_set(runtime, 5)?;
        }
        Ok(())
    });
    let captured = log.clone();
    effect(&runtime, root, move |runtime| {
        captured
            .borrow_mut()
            .push(input.try_get_copy(runtime)? + 100);
        Ok(())
    });
    flush(&runtime);
    log.borrow_mut().clear();
    input.try_set(&runtime, 1).unwrap();
    trigger.try_set(&runtime, 1).unwrap();
    let report = flush(&runtime);
    assert_eq!((report.rounds, report.callbacks), (2, 4));
    assert_eq!(*log.borrow(), [1, 105, 5]);
    check_queue(&runtime);
}

#[test]
fn repeated_lazy_memo_evaluations_in_one_round_are_fresh() {
    let (runtime, root) = setup();
    let input = signal(&runtime, root, 1);
    let memo = runtime
        .with_owner(root, |runtime| {
            runtime.memo(move |runtime| input.try_get_copy(runtime))
        })
        .unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let captured = seen.clone();
    effect(&runtime, root, move |runtime| {
        captured.borrow_mut().push(memo.try_get_copy(runtime)?);
        Ok(())
    });
    effect(&runtime, root, move |runtime| {
        input.try_set(runtime, 2)?;
        Ok(())
    });
    let captured = seen.clone();
    effect(&runtime, root, move |runtime| {
        captured.borrow_mut().push(memo.try_get_copy(runtime)?);
        Ok(())
    });
    let report = flush(&runtime);
    assert_eq!(*seen.borrow(), [1, 2, 2]);
    assert_eq!(report.callbacks, 4);
    check_queue(&runtime);
}

#[test]
fn creation_inside_round_is_deferred_and_not_run_synchronously() {
    let (runtime, root) = setup();
    let log = Rc::new(RefCell::new(Vec::new()));
    let captured = log.clone();
    effect(&runtime, root, move |runtime| {
        captured.borrow_mut().push(1);
        let child_log = captured.clone();
        runtime.effect_infallible(move |_| child_log.borrow_mut().push(2))?;
        assert_eq!(*captured.borrow(), [1]);
        Ok(())
    });
    let report = flush(&runtime);
    assert_eq!((report.rounds, report.callbacks), (2, 2));
    assert_eq!(*log.borrow(), [1, 2]);
    check_queue(&runtime);
}

#[test]
fn round_limit_and_budgets_preserve_pending_without_poison() {
    let (runtime, root) = setup();
    let input = signal(&runtime, root, 0);
    effect(&runtime, root, move |runtime| {
        let value = input.try_get_copy(runtime)?;
        input.try_set(runtime, value + 1)?;
        Ok(())
    });
    let report = runtime
        .flush(FlushOptions {
            max_rounds: 3,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        (report.outcome, report.rounds, report.callbacks),
        (FlushOutcome::RoundLimit, 3, 3)
    );
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    let report = runtime
        .flush(FlushOptions {
            max_work: Some(0),
            ..Default::default()
        })
        .unwrap();
    assert_eq!((report.outcome, report.rounds), (FlushOutcome::Yielded, 0));
    let report = runtime
        .flush(FlushOptions {
            deadline: Some(Instant::now() - Duration::from_secs(1)),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.outcome, FlushOutcome::Yielded);
    assert!(report.has_pending_effects);
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    check_queue(&runtime);
    runtime.shutdown().unwrap();
    assert!(!runtime.has_pending_effects());
}

#[test]
fn work_budget_finishes_started_round_even_if_over_budget() {
    let (runtime, root) = setup();
    let input = signal(&runtime, root, 0);
    effect(&runtime, root, move |runtime| {
        let value = input.try_get_copy(runtime)?;
        input.try_set(runtime, value + 1)?;
        Ok(())
    });
    for _ in 0..10 {
        effect(&runtime, root, |_| Ok(()));
    }
    let report = runtime
        .flush(FlushOptions {
            max_work: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        (report.outcome, report.rounds, report.processed_effects),
        (FlushOutcome::Yielded, 1, 11)
    );
    check_queue(&runtime);
}

#[test]
fn zero_round_limit_and_empty_zero_budget_are_not_failures() {
    let (runtime, root) = setup();
    assert_eq!(
        runtime
            .flush(FlushOptions {
                max_rounds: 0,
                ..Default::default()
            })
            .unwrap()
            .outcome,
        FlushOutcome::Stabilized
    );
    effect(&runtime, root, |_| Ok(()));
    assert_eq!(
        runtime
            .flush(FlushOptions {
                max_rounds: 0,
                ..Default::default()
            })
            .unwrap()
            .outcome,
        FlushOutcome::RoundLimit
    );
    assert_eq!(flush(&runtime).callbacks, 1);
    check_queue(&runtime);
}

#[test]
fn reentrant_flush_is_rejected_including_other_runtime_and_update() {
    let (runtime, root) = setup();
    let (other, _) = setup();
    let weak = other.downgrade();
    effect(&runtime, root, move |runtime| {
        assert_eq!(
            runtime.flush(Default::default()).unwrap_err(),
            RuntimeError::Reentrancy
        );
        assert_eq!(
            weak.upgrade()
                .unwrap()
                .flush(Default::default())
                .unwrap_err(),
            RuntimeError::Reentrancy
        );
        Ok(())
    });
    assert_eq!(flush(&runtime).callbacks, 1);
    let input = signal(&runtime, root, 0);
    input
        .try_update_cloned(&runtime, |_| {
            assert_eq!(
                runtime.flush(Default::default()).unwrap_err(),
                RuntimeError::Reentrancy
            )
        })
        .unwrap();
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    assert_eq!(other.status(), RuntimeStatus::Healthy);
}

#[test]
fn pending_and_current_disposal_skip_dead_tickets_and_reused_slots() {
    let (runtime, root) = setup();
    let doomed = Rc::new(Cell::new(None::<EffectHandle>));
    let captured = doomed.clone();
    effect(&runtime, root, move |runtime| {
        runtime.dispose(captured.get().unwrap())?;
        runtime.effect(|_| Ok(()))?;
        Ok(())
    });
    let old = effect(&runtime, root, |_| panic!("obsolete Current must not run"));
    doomed.set(Some(old));
    let pending = effect(&runtime, root, |_| panic!("cancelled pending must not run"));
    runtime.dispose(pending).unwrap();
    let report = flush(&runtime);
    assert_eq!((report.rounds, report.callbacks), (2, 2));
    check_queue(&runtime);
}

#[test]
fn self_disposal_releases_callback_after_it_finishes_and_does_not_commit() {
    let (runtime, root) = setup();
    let holder = Rc::new(Cell::new(None::<EffectHandle>));
    let captured = holder.clone();
    let done = Rc::new(Cell::new(false));
    let captured_done = done.clone();
    let handle = effect(&runtime, root, move |runtime| {
        runtime.dispose(captured.get().unwrap())?;
        assert_eq!(runtime.node_count(), 0);
        captured_done.set(true);
        Ok(())
    });
    holder.set(Some(handle));
    assert_eq!(flush(&runtime).callbacks, 1);
    assert!(done.get());
    assert!(!runtime.has_pending_effects());
    check_queue(&runtime);
}

#[test]
fn owner_disposal_rejects_new_inscriptions_and_cancels_current_children() {
    let (runtime, root) = setup();
    let child = runtime.create_owner(root).unwrap();
    effect(&runtime, root, move |runtime| {
        runtime.dispose(root)?;
        assert_eq!(runtime.effect(|_| Ok(())), Err(RuntimeError::OwnerDisposed));
        Ok(())
    });
    effect(&runtime, child, |_| panic!("disposed child"));
    assert_eq!(flush(&runtime).callbacks, 1);
    assert_eq!(runtime.owner_count(), 0);
    check_queue(&runtime);
}

#[test]
fn shutdown_during_effect_cancels_all_tickets_without_reentry() {
    let (runtime, root) = setup();
    effect(&runtime, root, |runtime| runtime.shutdown());
    effect(&runtime, root, |_| panic!("closed"));
    assert_eq!(flush(&runtime).callbacks, 1);
    assert_eq!(runtime.status(), RuntimeStatus::Closed);
    assert!(!runtime.has_pending_effects());
    check_queue(&runtime);
}

#[test]
fn actual_memo_cycle_reports_failure_not_a_round_limit() {
    let (runtime, root) = setup();
    let holder = Rc::new(Cell::new(None::<crate::Memo<i32>>));
    let captured = holder.clone();
    let memo = runtime
        .with_owner(root, |runtime| {
            runtime.memo(move |runtime| captured.get().unwrap().try_get_copy(runtime))
        })
        .unwrap();
    holder.set(Some(memo));
    effect(&runtime, root, move |runtime| {
        memo.try_get_copy(runtime)?;
        Ok(())
    });
    let report = flush(&runtime);
    assert_eq!(report.outcome, FlushOutcome::Failed);
    assert_eq!(report.failure.as_deref(), Some(&RuntimeError::Cycle));
    assert_eq!(report.callbacks, 1);
    assert_eq!(runtime.status(), RuntimeStatus::Poisoned);
    check_queue(&runtime);
    runtime.shutdown().unwrap();
}

#[test]
fn check_updates_memo_and_consumes_marking_before_callback_without_extra_ticket() {
    let (runtime, root) = setup();
    let input = signal(&runtime, root, 1);
    let memo = runtime
        .with_owner(root, |runtime| {
            runtime.memo(move |runtime| input.try_get_copy(runtime))
        })
        .unwrap();
    effect(&runtime, root, move |runtime| {
        memo.try_get_copy(runtime)?;
        Ok(())
    });
    flush(&runtime);
    input.try_set(&runtime, 2).unwrap();
    let report = flush(&runtime);
    assert_eq!((report.rounds, report.callbacks), (1, 1));
    assert!(!report.has_pending_effects);
    check_queue(&runtime);
}

#[test]
fn creating_without_owner_and_closed_flush_are_explicit_entry_errors() {
    let runtime = Runtime::new();
    assert_eq!(
        runtime.effect(|_| panic!("no owner")),
        Err(RuntimeError::MissingOwner)
    );
    assert!(!runtime.has_pending_effects());
    runtime.shutdown().unwrap();
    assert_eq!(
        runtime.flush(Default::default()).unwrap_err(),
        RuntimeError::RuntimeClosed
    );
}
