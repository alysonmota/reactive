use super::*;

/// Counts scheduler requests and checks what a hook can observe.
fn install(runtime: &Runtime) -> Rc<Cell<usize>> {
    let calls = Rc::new(Cell::new(0));
    let captured = calls.clone();
    runtime
        .set_request_flush_hook(move |runtime| {
            assert!(runtime.flush_notification_outstanding());
            assert!(runtime.has_pending_effects());
            captured.set(captured.get() + 1);
        })
        .unwrap();
    calls
}

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

fn setup() -> (Runtime, OwnerHandle, Signal<i32>) {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let input = runtime
        .with_owner(root, |runtime| runtime.signal(0))
        .unwrap();
    (runtime, root, input)
}

fn observe(runtime: &Runtime, root: OwnerHandle, input: Signal<i32>) {
    runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                input.try_get_copy(runtime)?;
                Ok(())
            })
        })
        .unwrap();
}

#[test]
fn installation_and_writes_coalesce_until_flush_consumes_request() {
    let (runtime, root, input) = setup();
    let calls = install(&runtime);
    assert_eq!(calls.get(), 0);
    input.try_set(&runtime, 1).unwrap();
    assert_eq!(calls.get(), 0); // No effect work.
    observe(&runtime, root, input);
    assert_eq!(calls.get(), 1);
    for value in 2..100 {
        input.try_set(&runtime, value).unwrap();
    }
    assert_eq!(calls.get(), 1);
    runtime.flush(Default::default()).unwrap();
    assert!(!runtime.flush_notification_outstanding());
    input.try_set(&runtime, 100).unwrap();
    assert_eq!(calls.get(), 2);
    runtime.flush(Default::default()).unwrap();
    input.try_set(&runtime, 100).unwrap();
    assert_eq!(calls.get(), 2); // Equality cut.
}

#[test]
fn batch_error_is_not_a_transaction_and_still_notifies_without_poison() {
    let (runtime, root, input) = setup();
    observe(&runtime, root, input);
    runtime.flush(Default::default()).unwrap();
    let calls = install(&runtime);
    let result: Result<(), _> = runtime.batch(|runtime| {
        input.try_set(runtime, 5)?;
        Err(RuntimeError::CallbackFailed("host"))
    });
    assert_eq!(result, Err(RuntimeError::CallbackFailed("host")));
    assert_eq!(input.try_peek_copy(&runtime).unwrap(), 5);
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    assert_eq!(calls.get(), 1);
}

#[test]
fn hook_rejects_all_reactive_mutation_and_synchronous_flush_without_consuming_flag() {
    let (runtime, root, input) = setup();
    let (other, _, external) = setup();
    let weak = other.downgrade();
    runtime
        .set_request_flush_hook(move |runtime| {
            assert_eq!(input.try_get_copy(runtime), Err(RuntimeError::Reentrancy));
            assert_eq!(input.try_set(runtime, 2), Err(RuntimeError::Reentrancy));
            assert_eq!(runtime.effect(|_| Ok(())), Err(RuntimeError::Reentrancy));
            assert_eq!(runtime.dispose(root), Err(RuntimeError::Reentrancy));
            assert_eq!(
                runtime.flush(Default::default()).unwrap_err(),
                RuntimeError::Reentrancy
            );
            assert_eq!(
                runtime.clear_request_flush_hook(),
                Err(RuntimeError::Reentrancy)
            );
            assert_eq!(
                runtime.set_request_flush_hook(|_| ()),
                Err(RuntimeError::Reentrancy)
            );
            assert_eq!(
                runtime.rearm_flush_notification(),
                Err(RuntimeError::Reentrancy)
            );
            assert_eq!(runtime.batch(|_| Ok(())), Err(RuntimeError::Reentrancy));
            let other = weak.upgrade().unwrap();
            assert_eq!(external.try_set(&other, 2), Err(RuntimeError::Reentrancy));
            assert_eq!(
                other.flush(Default::default()).unwrap_err(),
                RuntimeError::Reentrancy
            );
            assert!(runtime.flush_notification_outstanding());
        })
        .unwrap();
    observe(&runtime, root, input);
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    assert_eq!(other.status(), RuntimeStatus::Healthy);
    assert_eq!(input.try_peek_copy(&runtime).unwrap(), 0);
    runtime.flush(Default::default()).unwrap();
}

#[test]
fn replacement_removal_and_rearm_preserve_work_and_host_responsibility() {
    let (runtime, root, input) = setup();
    observe(&runtime, root, input);
    let old = install(&runtime);
    assert_eq!(old.get(), 1);
    let new = install(&runtime);
    assert_eq!((old.get(), new.get()), (1, 1));
    runtime.rearm_flush_notification().unwrap();
    assert_eq!(new.get(), 2);
    runtime.clear_request_flush_hook().unwrap();
    assert!(!runtime.flush_notification_outstanding());
    assert!(runtime.has_pending_effects());
    runtime.rearm_flush_notification().unwrap();
    assert!(!runtime.flush_notification_outstanding());
    let last = install(&runtime);
    assert_eq!(last.get(), 1);
    runtime.flush(Default::default()).unwrap();
    runtime.rearm_flush_notification().unwrap();
    assert_eq!(last.get(), 1);
}

#[test]
fn yielded_and_round_limited_flush_rearm_only_after_restoring_contexts() {
    let (runtime, root, input) = setup();
    let calls = install(&runtime);
    runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                assert!(!runtime.flush_notification_outstanding());
                let value = input.try_get_copy(runtime)?;
                input.try_set(runtime, value + 1)?;
                Ok(())
            })
        })
        .unwrap();
    assert_eq!(calls.get(), 1);
    let report = runtime
        .flush(FlushOptions {
            max_rounds: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.outcome, FlushOutcome::RoundLimit);
    assert_eq!(calls.get(), 2);
    let report = runtime
        .flush(FlushOptions {
            max_work: Some(0),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.outcome, FlushOutcome::Yielded);
    assert_eq!(calls.get(), 3);
    runtime.shutdown().unwrap();
    assert!(!runtime.flush_notification_outstanding());
    assert_eq!(calls.get(), 3);
}

#[test]
fn cleanup_writes_notify_after_disposal_guards_restore_and_dead_work_is_ignored() {
    let (runtime, root, input) = setup();
    observe(&runtime, root, input);
    runtime.flush(Default::default()).unwrap();
    let calls = install(&runtime);
    let doomed = runtime.create_root().unwrap();
    runtime
        .with_owner(doomed, |runtime| {
            runtime.on_cleanup(move |runtime| {
                input.try_set(runtime, 5)?;
                Ok(())
            })
        })
        .unwrap();
    runtime.dispose(doomed).unwrap();
    assert_eq!(calls.get(), 1);
    runtime.dispose(root).unwrap();
    runtime.rearm_flush_notification().unwrap();
    assert_eq!(calls.get(), 1);
    assert!(!runtime.has_pending_effects());
    assert!(!runtime.flush_notification_outstanding());
}

#[test]
fn update_notification_waits_for_the_entire_outer_operation() {
    let (runtime, root, input) = setup();
    observe(&runtime, root, input);
    runtime.flush(Default::default()).unwrap();
    let calls = install(&runtime);
    let result = input.try_update_cloned(&runtime, |_| {
        input.try_set(&runtime, 3).unwrap();
        assert_eq!(calls.get(), 0);
    });
    assert_eq!(result, Err(RuntimeError::UpdateConflict));
    assert_eq!(calls.get(), 1);
}

#[test]
fn retired_hook_captures_drop_outside_borrows_under_destructor_capabilities() {
    struct Capture(crate::WeakRuntime, Rc<Cell<usize>>);
    impl Drop for Capture {
        fn drop(&mut self) {
            let runtime = self.0.upgrade().unwrap();

            assert_eq!(runtime.create_root(), Err(RuntimeError::Reentrancy));
            self.1.set(self.1.get() + 1);
        }
    }
    let (runtime, _, _) = setup();
    let drops = Rc::new(Cell::new(0));
    let capture = Capture(runtime.downgrade(), drops.clone());
    runtime
        .set_request_flush_hook(move |_| {
            let _capture = &capture;
        })
        .unwrap();
    runtime.set_request_flush_hook(|_| ()).unwrap();
    assert_eq!(drops.get(), 1);
    runtime.clear_request_flush_hook().unwrap();
}

#[test]
fn notifications_are_scheduler_requests_not_window_or_graphics_work() {
    let (runtime, root, input) = setup();
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    runtime
        .set_request_flush_hook(move |_| captured.borrow_mut().push("flush requested"))
        .unwrap();
    observe(&runtime, root, input);
    assert_eq!(*events.borrow(), ["flush requested"]);
    // The host handles the event later, after the hook returns.
    assert_eq!(
        runtime.flush(Default::default()).unwrap().outcome,
        FlushOutcome::Stabilized
    );
    assert!(!runtime.has_pending_effects());
}

#[test]
fn deferred_foreign_runtime_work_can_notify_at_a_host_lazy_evaluation_exit() {
    let (runtime, root, input) = setup();
    let memo = runtime
        .with_owner(root, |runtime| {
            runtime.memo(move |runtime| input.try_get_copy(runtime))
        })
        .unwrap();
    memo.try_get_copy(&runtime).unwrap();
    let calls = install(&runtime);
    let (other, other_root, _) = setup();
    let weak = runtime.downgrade();
    other
        .with_owner(other_root, |other| {
            other.effect(move |_| {
                let runtime = weak.upgrade().unwrap();
                input.try_set(&runtime, 1)?;
                runtime.with_owner(root, |runtime| runtime.effect(|_| Ok(())))?;
                Ok(())
            })
        })
        .unwrap();
    other.flush(Default::default()).unwrap();
    // No global runtime registry: callbacks never synchronously notify a
    // foreign runtime under the outer thread's restricted capabilities.
    assert_eq!(calls.get(), 0);
    assert_eq!(memo.try_peek_copy(&runtime).unwrap(), 1);
    assert_eq!(calls.get(), 1);
    runtime.flush(Default::default()).unwrap();
}

#[test]
fn final_facade_drops_hook_captures_under_destructor_guard_without_invoking_it() {
    struct Capture(Runtime, Rc<Cell<usize>>);
    impl Drop for Capture {
        fn drop(&mut self) {
            assert_eq!(self.0.create_root(), Err(RuntimeError::Reentrancy));
            self.1.set(self.1.get() + 1);
        }
    }
    let (runtime, _, _) = setup();
    let (other, _, _) = setup();
    let drops = Rc::new(Cell::new(0));
    let capture = Capture(other.clone(), drops.clone());
    runtime
        .set_request_flush_hook(move |_| {
            let _capture = &capture;
            panic!("not an implicit final flush");
        })
        .unwrap();
    drop(runtime);
    assert_eq!(drops.get(), 1);
    assert_eq!(other.status(), RuntimeStatus::Healthy);
}
