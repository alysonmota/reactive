use super::*;

use std::cell::{Cell, RefCell};

fn setup() -> (Runtime, OwnerHandle) {
    let runtime = Runtime::new();
    let owner = runtime.create_root().unwrap();
    (runtime, owner)
}

fn signal(runtime: &Runtime, owner: OwnerHandle, initial: i32) -> Signal<i32> {
    runtime
        .with_owner(owner, |runtime| runtime.signal(initial))
        .unwrap()
}

fn flush(runtime: &Runtime) -> crate::FlushReport {
    runtime.flush(Default::default()).unwrap()
}

#[test]
fn shutdown_cross_root_failures_drain_in_order_and_preserve_first_failure() {
    let rt = Runtime::new();
    let a = rt.create_root().unwrap();
    let b = rt.create_root().unwrap();
    let log = Rc::new(RefCell::new(Vec::new()));
    for (owner, label) in [(a, 1), (b, 2)] {
        let log = log.clone();
        rt.with_owner(owner, |rt| {
            rt.on_cleanup(move |_| {
                log.borrow_mut().push(label);
                Err(if label == 2 {
                    RuntimeError::CounterExhausted
                } else {
                    RuntimeError::InvalidHandle
                })
            })
        })
        .unwrap();
    }
    assert_eq!(rt.shutdown(), Err(RuntimeError::CounterExhausted));
    assert_eq!(*log.borrow(), [2, 1]);
    assert_eq!(
        rt.first_failure().as_deref(),
        Some(&RuntimeError::CounterExhausted)
    );
    assert_eq!(
        rt.secondary_failures()
            .iter()
            .map(|error| *error.as_ref())
            .collect::<Vec<_>>(),
        [RuntimeError::InvalidHandle]
    );
    rt.shutdown().unwrap();
    rt.verify_invariants().unwrap();
}

#[test]
fn shutdown_panic_drains_other_roots_and_keeps_original_payload() {
    let rt = Runtime::new();
    let a = rt.create_root().unwrap();
    let b = rt.create_root().unwrap();
    let attempts = Rc::new(Cell::new(0));
    let captured = attempts.clone();
    rt.with_owner(a, |rt| {
        rt.on_cleanup(move |_| {
            captured.set(captured.get() + 1);
            Err(RuntimeError::InvalidHandle)
        })
    })
    .unwrap();
    rt.with_owner(b, |rt| {
        rt.on_cleanup(|_| std::panic::panic_any("shutdown root b"))
    })
    .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.shutdown()));
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"shutdown root b")
    );
    assert_eq!(attempts.get(), 1);
    assert_eq!(rt.first_failure().as_deref(), Some(&RuntimeError::Panic));
    assert_eq!(
        rt.secondary_failures()[0].as_ref(),
        &RuntimeError::InvalidHandle
    );
    rt.verify_invariants().unwrap();
    rt.shutdown().unwrap();
    assert_eq!(attempts.get(), 1);
}

#[test]
fn descendants_before_parent_and_lifo_cleanups_with_entire_subtree_dead() {
    let (runtime, root) = setup();
    let child = runtime.create_owner(root).unwrap();
    let grandchild = runtime.create_owner(child).unwrap();
    let input = signal(&runtime, grandchild, 1);
    let log = Rc::new(RefCell::new(Vec::new()));
    for (owner, label) in [(root, 1), (root, 2), (child, 3), (grandchild, 4)] {
        let log = log.clone();
        runtime
            .with_owner(owner, |runtime| {
                runtime.on_cleanup(move |runtime| {
                    assert_eq!(
                        input.try_peek_copy(runtime),
                        Err(RuntimeError::InvalidHandle)
                    );
                    assert_eq!(runtime.dispose(root)?, DisposeOutcome::AlreadyDisposed);
                    assert_eq!(runtime.dispose(child)?, DisposeOutcome::AlreadyDisposed);
                    log.borrow_mut().push(label);
                    Ok(())
                })
            })
            .unwrap();
    }
    assert!(log.borrow().is_empty());
    runtime.dispose(root).unwrap();
    assert_eq!(*log.borrow(), [4, 3, 2, 1]);
    runtime.dispose(root).unwrap();
    assert_eq!(log.borrow().len(), 4);
    assert_eq!(runtime.owner_count(), 0);
}

#[test]
fn reexecution_disposes_previous_content_but_preserves_computation() {
    let (runtime, root) = setup();
    let trigger = signal(&runtime, root, 0);
    let scopes = Rc::new(RefCell::new(Vec::new()));
    let children = Rc::new(RefCell::new(Vec::new()));
    let values = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::new(RefCell::new(Vec::new()));
    let (captured_scopes, captured_children, captured_values, captured_log) = (
        scopes.clone(),
        children.clone(),
        values.clone(),
        log.clone(),
    );
    let effect = runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                let value = trigger.try_get_copy(runtime)?;
                captured_scopes
                    .borrow_mut()
                    .push(runtime.current_owner()?.unwrap());
                captured_values.borrow_mut().push(runtime.signal(value)?);
                let child = runtime.create_owner(runtime.current_owner()?.unwrap())?;
                captured_children.borrow_mut().push(child);
                let log = captured_log.clone();
                runtime.on_cleanup_infallible(move |_| log.borrow_mut().push(value))?;
                Ok(())
            })
        })
        .unwrap();
    flush(&runtime);
    let old_scope = scopes.borrow()[0];
    let old_signal = values.borrow()[0];
    let old_child = children.borrow()[0];
    trigger.try_set(&runtime, 1).unwrap();
    assert_eq!(flush(&runtime).callbacks, 1);
    assert_eq!(*log.borrow(), [0]);
    assert!(effect.validate(&runtime).is_ok());
    assert_eq!(
        old_scope.validate(&runtime),
        Err(RuntimeError::InvalidHandle)
    );
    assert_eq!(
        old_child.validate(&runtime),
        Err(RuntimeError::InvalidHandle)
    );
    assert_eq!(
        old_signal.try_peek_copy(&runtime),
        Err(RuntimeError::InvalidHandle)
    );
    assert_ne!(old_scope, scopes.borrow()[1]);
    assert_eq!(
        runtime.dispose(old_scope),
        Ok(DisposeOutcome::AlreadyDisposed)
    );
    runtime.dispose(effect).unwrap();
    assert_eq!(*log.borrow(), [0, 1]);
    assert_eq!(runtime.owner_count(), 1);
    assert_eq!(runtime.node_count(), 1);
    runtime.verify_invariants().unwrap();
}

#[test]
fn old_child_current_ticket_is_cancelled_before_parent_reexecution() {
    let (runtime, root) = setup();
    let trigger = signal(&runtime, root, 0);
    let log = Rc::new(RefCell::new(Vec::new()));
    let captured = log.clone();
    runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                let version = trigger.try_get_copy(runtime)?;
                let log = captured.clone();
                runtime.effect(move |runtime| {
                    trigger.try_get_copy(runtime)?;
                    log.borrow_mut().push(version);
                    Ok(())
                })?;
                Ok(())
            })
        })
        .unwrap();
    flush(&runtime);
    trigger.try_set(&runtime, 1).unwrap();
    let report = flush(&runtime);
    assert_eq!((report.rounds, report.callbacks), (2, 2));
    assert_eq!(*log.borrow(), [0, 1]);
    assert!(!runtime.has_pending_effects());
    runtime.verify_invariants().unwrap();
}

#[test]
fn cleanup_writes_are_untracked_and_consumed_before_the_next_callback() {
    let (runtime, root) = setup();
    let trigger = signal(&runtime, root, 0);
    let input = signal(&runtime, root, 0);
    let unrelated = signal(&runtime, root, 0);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let captured = seen.clone();
    let effect = runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                trigger.try_get_copy(runtime)?;
                captured.borrow_mut().push(input.try_get_copy(runtime)?);
                runtime.on_cleanup(move |runtime| {
                    unrelated.try_get_copy(runtime)?;
                    input.try_set(runtime, 5)?;
                    assert_eq!(
                        runtime.on_cleanup(|_| Ok(())),
                        Err(RuntimeError::Reentrancy)
                    );
                    assert_eq!(runtime.signal(1), Err(RuntimeError::Reentrancy));
                    assert_eq!(
                        runtime.flush(Default::default()).unwrap_err(),
                        RuntimeError::Reentrancy
                    );
                    Ok(())
                })?;
                Ok(())
            })
        })
        .unwrap();
    flush(&runtime);
    trigger.try_set(&runtime, 1).unwrap();
    assert_eq!(flush(&runtime).rounds, 1);
    assert_eq!(*seen.borrow(), [0, 5]);
    unrelated.try_set(&runtime, 1).unwrap();
    assert!(!runtime.has_pending_effects());
    runtime.dispose(effect).unwrap();
    runtime.verify_invariants().unwrap();
}

#[test]
fn cleanup_can_dispose_other_targets_and_cross_runtime_reads_are_not_tracked() {
    let (runtime, root) = setup();
    let doomed = runtime.create_root().unwrap();
    let (other, other_root) = setup();
    let external = signal(&other, other_root, 1);
    let weak = other.downgrade();
    runtime
        .with_owner(root, |runtime| {
            runtime.on_cleanup(move |runtime| {
                let other = weak.upgrade().unwrap();
                assert_eq!(external.try_get_copy(&other)?, 1);
                external.try_set(&other, 2)?;
                runtime.dispose(doomed)?;
                Ok(())
            })
        })
        .unwrap();
    runtime.dispose(root).unwrap();
    assert_eq!(external.try_peek_copy(&other).unwrap(), 2);
    assert_eq!(runtime.owner_count(), 0);
}

#[test]
fn cleanup_self_disposal_during_cleaning_skips_the_new_callback() {
    let (runtime, root) = setup();
    let trigger = signal(&runtime, root, 0);
    let holder = Rc::new(Cell::new(None::<EffectHandle>));
    let calls = Rc::new(Cell::new(0));
    let (captured, count) = (holder.clone(), calls.clone());
    let effect = runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                trigger.try_get_copy(runtime)?;
                count.set(count.get() + 1);
                let holder = captured.clone();
                runtime.on_cleanup(move |runtime| {
                    runtime.dispose(holder.get().unwrap())?;
                    Ok(())
                })?;
                Ok(())
            })
        })
        .unwrap();
    holder.set(Some(effect));
    flush(&runtime);
    trigger.try_set(&runtime, 1).unwrap();
    let report = flush(&runtime);
    assert_eq!(
        (report.outcome, report.callbacks),
        (FlushOutcome::Stabilized, 0)
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(effect.validate(&runtime), Err(RuntimeError::InvalidHandle));
    assert!(!runtime.has_pending_effects());
    runtime.verify_invariants().unwrap();
}

#[test]
fn cleanup_owner_disposal_during_cleaning_prevents_scope_resurrection() {
    let (runtime, root) = setup();
    let trigger = signal(&runtime, root, 0);
    runtime
        .with_owner(root, |runtime| {
            runtime.effect(move |runtime| {
                trigger.try_get_copy(runtime)?;
                runtime.on_cleanup(move |runtime| {
                    runtime.dispose(root)?;
                    Ok(())
                })?;
                Ok(())
            })
        })
        .unwrap();
    flush(&runtime);
    trigger.try_set(&runtime, 1).unwrap();
    assert_eq!(flush(&runtime).callbacks, 0);
    assert_eq!((runtime.owner_count(), runtime.node_count()), (0, 0));
}

#[test]
fn failed_cleanup_runs_remaining_once_and_records_secondary_failures() {
    let (runtime, root) = setup();
    let survivor = runtime.create_root().unwrap();
    let input = signal(&runtime, survivor, 0);
    let calls = Rc::new(RefCell::new(Vec::new()));
    for label in 0..3 {
        let calls = calls.clone();
        runtime
            .with_owner(root, |runtime| {
                runtime.on_cleanup(move |runtime| {
                    calls.borrow_mut().push(label);
                    if label < 2 {
                        assert_eq!(input.try_set(runtime, 1), Err(RuntimeError::Poisoned));
                    }
                    Err(RuntimeError::CallbackFailed(match label {
                        2 => "first",
                        1 => "second",
                        _ => "third",
                    }))
                })
            })
            .unwrap();
    }
    assert_eq!(
        runtime.dispose(root),
        Err(RuntimeError::CallbackFailed("first"))
    );
    assert_eq!(*calls.borrow(), [2, 1, 0]);
    assert_eq!(
        runtime.first_failure().as_deref(),
        Some(&RuntimeError::CallbackFailed("first"))
    );
    assert_eq!(
        runtime
            .secondary_failures()
            .iter()
            .map(|error| error.as_ref())
            .collect::<Vec<_>>(),
        [
            &RuntimeError::CallbackFailed("second"),
            &RuntimeError::CallbackFailed("third")
        ]
    );
    assert_eq!(runtime.dispose(root), Ok(DisposeOutcome::AlreadyDisposed));
    runtime.shutdown().unwrap();
}

#[test]
fn cleanup_panic_and_capture_drop_panic_drain_all_and_preserve_original_panic() {
    struct PanicDrop;
    impl Drop for PanicDrop {
        fn drop(&mut self) {
            std::panic::panic_any("capture drop");
        }
    }
    let (runtime, root) = setup();
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    runtime
        .with_owner(root, |runtime| {
            runtime.on_cleanup_infallible(move |_| count.set(count.get() + 1))
        })
        .unwrap();
    let capture = PanicDrop;
    runtime
        .with_owner(root, |runtime| {
            runtime.on_cleanup(move |_| {
                let _capture = &capture;
                std::panic::panic_any("cleanup");
            })
        })
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.dispose(root)));
    assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"cleanup"));
    assert_eq!(calls.get(), 1);
    assert_eq!(runtime.owner_count(), 0);
    assert_eq!(
        runtime.first_failure().as_deref(),
        Some(&RuntimeError::Panic)
    );
    assert_eq!(runtime.secondary_failures().len(), 1);
    assert_eq!(runtime.dispose(root), Ok(DisposeOutcome::AlreadyDisposed));
    assert_unrestricted();
}

#[test]
fn memo_and_its_internal_cleanups_cannot_expand_pure_capabilities() {
    let (runtime, root) = setup();
    let input = signal(&runtime, root, 0);
    let scope = Rc::new(Cell::new(None));
    let captured = scope.clone();
    let memo = runtime
        .with_owner(root, |runtime| {
            runtime.memo(move |runtime| {
                captured.set(runtime.current_owner()?);
                assert_eq!(
                    runtime.on_cleanup(|_| Ok(())),
                    Err(RuntimeError::MutationForbidden)
                );
                input.try_get_copy(runtime)
            })
        })
        .unwrap();
    memo.try_get_copy(&runtime).unwrap();
    runtime
        .with_owner(scope.get().unwrap(), |runtime| {
            runtime.on_cleanup(move |runtime| {
                assert_eq!(input.try_set(runtime, 5), Err(RuntimeError::WriteForbidden));
                assert_eq!(runtime.dispose(root), Err(RuntimeError::MutationForbidden));
                Ok(())
            })
        })
        .unwrap();
    input.try_set(&runtime, 1).unwrap();
    assert_eq!(memo.try_get_copy(&runtime).unwrap(), 1);
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    runtime.shutdown().unwrap();
}

#[test]
fn final_facade_drop_drops_cleanup_captures_but_never_invokes_cleanup() {
    struct DropCount(Rc<Cell<usize>>);
    impl Drop for DropCount {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let (runtime, root) = setup();
    let drops = Rc::new(Cell::new(0));
    let capture = DropCount(drops.clone());
    runtime
        .with_owner(root, |runtime| {
            runtime.on_cleanup(move |_| {
                let _capture = &capture;
                panic!("implicit cleanup is forbidden");
            })
        })
        .unwrap();
    drop(runtime);
    assert_eq!(drops.get(), 1);
}

#[test]
fn shutdown_attempts_cleanups_even_after_poison_without_writes_or_effects() {
    let (runtime, root) = setup();
    let input = signal(&runtime, root, 0);
    let calls = Rc::new(Cell::new(0));
    let captured = calls.clone();
    runtime
        .with_owner(root, |runtime| {
            runtime.on_cleanup(move |runtime| {
                captured.set(captured.get() + 1);
                assert_eq!(input.try_get_copy(runtime), Err(RuntimeError::Poisoned));
                assert_eq!(runtime.effect(|_| Ok(())), Err(RuntimeError::Poisoned));
                Ok(())
            })
        })
        .unwrap();
    runtime
        .with_owner(root, |runtime| {
            runtime.effect(|_| Err(RuntimeError::CallbackFailed("effect")))
        })
        .unwrap();
    assert_eq!(flush(&runtime).outcome, FlushOutcome::Failed);
    runtime.shutdown().unwrap();
    runtime.shutdown().unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!((runtime.owner_count(), runtime.node_count()), (0, 0));
    assert!(!runtime.has_pending_effects());
}

#[test]
fn cleanup_registration_errors_do_not_poison_or_invoke_callbacks() {
    let runtime = Runtime::new();
    assert_eq!(
        runtime.on_cleanup(|_| panic!("no owner")),
        Err(RuntimeError::MissingOwner)
    );
    let root = runtime.create_root().unwrap();
    runtime
        .with_owner(root, |runtime| {
            runtime.dispose(root)?;
            assert_eq!(
                runtime.on_cleanup(|_| panic!("dead owner")),
                Err(RuntimeError::OwnerDisposed)
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
}
