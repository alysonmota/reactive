use super::*;

use std::cell::Cell;

fn setup<T: PartialEq + 'static>(value: T) -> (Runtime, OwnerHandle, Signal<T>) {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let signal = runtime
        .with_owner(root, |runtime| runtime.signal(value))
        .unwrap();
    (runtime, root, signal)
}

#[test]
fn creation_requires_explicit_live_owner() {
    let runtime = Runtime::new();
    assert_eq!(runtime.signal(1), Err(RuntimeError::MissingOwner));
    assert_eq!(
        runtime.signal_with(1, |_, _| false),
        Err(RuntimeError::MissingOwner)
    );
    assert_eq!(runtime.node_count(), 0);
    let root = runtime.create_root().unwrap();
    runtime
        .with_owner(root, |runtime| {
            runtime.dispose(root)?;
            assert_eq!(runtime.signal(1), Err(RuntimeError::OwnerDisposed));
            Ok(())
        })
        .unwrap();
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
}

#[test]
fn borrowed_reads_do_not_clone_but_clone_and_update_are_explicit() {
    struct Counted {
        value: u32,
        clones: Rc<Cell<usize>>,
    }
    impl Clone for Counted {
        fn clone(&self) -> Self {
            self.clones.set(self.clones.get() + 1);
            Self {
                value: self.value,
                clones: self.clones.clone(),
            }
        }
    }
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let clones = Rc::new(Cell::new(0));
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal_with(
                Counted {
                    value: 1,
                    clones: clones.clone(),
                },
                |left, right| left.value == right.value,
            )
        })
        .unwrap();
    let previous = signal.try_with(&runtime, |value| value.value).unwrap();
    signal.try_peek_with(&runtime, |_| ()).unwrap();
    signal.try_with(&runtime, |_| ()).unwrap();
    assert_eq!(clones.get(), 0);
    signal
        .try_update_cloned(&runtime, |value| value.value += 1)
        .unwrap();
    assert_eq!(clones.get(), 1);
    assert_eq!(signal.try_with(&runtime, |value| value.value).unwrap(), 2);
    assert_eq!(previous, 1);
    assert_eq!(signal.try_get_cloned(&runtime).unwrap().value, 2);
    assert_eq!(clones.get(), 2);
}

#[test]
fn update_conflict_does_not_overwrite_retry_or_compare_stale_candidate() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let comparisons = Rc::new(Cell::new(0));
    let calls = comparisons.clone();
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal_with(0_u32, move |a, b| {
                calls.set(calls.get() + 1);
                a == b
            })
        })
        .unwrap();
    let callbacks = Cell::new(0);
    let result = signal.try_update_cloned(&runtime, |value| {
        callbacks.set(callbacks.get() + 1);
        signal.try_set(&runtime, 10).unwrap();
        *value = 1;
    });
    assert_eq!(result, Err(RuntimeError::UpdateConflict));
    assert_eq!(signal.try_get_copy(&runtime).unwrap(), 10);
    assert_eq!(callbacks.get(), 1);
    assert_eq!(comparisons.get(), 1); // Only the nested set was compared.
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
}

struct CloneProbe {
    value: u32,
    runtime: WeakRuntime,
    clones: Rc<Cell<usize>>,
    on_clone: Option<Rc<dyn Fn()>>,
}

impl Clone for CloneProbe {
    fn clone(&self) -> Self {
        self.clones.set(self.clones.get() + 1);
        if let Some(runtime) = self.runtime.upgrade() {
            assert_eq!(
                runtime.create_root().map(drop),
                Err(RuntimeError::Reentrancy)
            );
            assert_eq!(
                runtime.flush(Default::default()).map(drop),
                Err(RuntimeError::Reentrancy)
            );
        }
        if let Some(callback) = &self.on_clone {
            callback()
        }
        Self {
            value: self.value,
            runtime: self.runtime.clone(),
            clones: self.clones.clone(),
            on_clone: self.on_clone.clone(),
        }
    }
}

#[test]
fn clone_write_reentrancy_is_rejected_without_preventing_working_copy_commit() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let clones = Rc::new(Cell::new(0));
    let holder = Rc::new(Cell::new(None::<Signal<CloneProbe>>));
    let captured = holder.clone();
    let weak = runtime.downgrade();
    let clone_count = clones.clone();
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal_with(
                CloneProbe {
                    value: 0,
                    runtime: runtime.downgrade(),
                    clones: clones.clone(),
                    on_clone: Some(Rc::new(move || {
                        let runtime = weak.upgrade().unwrap();
                        assert_eq!(
                            captured.get().unwrap().try_set(
                                &runtime,
                                CloneProbe {
                                    value: 10,
                                    runtime: runtime.downgrade(),
                                    clones: clone_count.clone(),
                                    on_clone: None,
                                },
                            ),
                            Err(RuntimeError::Reentrancy)
                        );
                    })),
                },
                |a, b| a.value == b.value,
            )
        })
        .unwrap();
    holder.set(Some(signal));
    let callbacks = Cell::new(0);
    let result = signal.try_update_cloned(&runtime, |value| {
        callbacks.set(callbacks.get() + 1);
        value.value = 1;
    });
    assert_eq!(result, Ok(()));
    assert_eq!(signal.try_with(&runtime, |value| value.value).unwrap(), 1);
    assert_eq!(clones.get(), 1);
    assert_eq!(callbacks.get(), 1);
}

#[test]
fn clone_cannot_dispose_target_and_working_copy_commits_after_borrow_ends() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let weak = runtime.downgrade();
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal_with(
                CloneProbe {
                    value: 0,
                    runtime: runtime.downgrade(),
                    clones: Rc::new(Cell::new(0)),
                    on_clone: Some(Rc::new(move || {
                        assert_eq!(
                            weak.upgrade().unwrap().dispose(root),
                            Err(RuntimeError::Reentrancy)
                        );
                    })),
                },
                |a, b| a.value == b.value,
            )
        })
        .unwrap();
    assert_eq!(
        signal.try_update_cloned(&runtime, |value| value.value = 1),
        Ok(())
    );
    assert_eq!(runtime.node_count(), 1);
    assert_eq!(runtime.status(), RuntimeStatus::Healthy);
}

#[test]
fn clone_panic_poison_does_not_run_callback_or_invalidate_previous_snapshot() {
    #[derive(PartialEq)]
    struct PanicClone(u32);
    impl Clone for PanicClone {
        fn clone(&self) -> Self {
            panic!("clone panic")
        }
    }
    let (runtime, _, signal) = setup(PanicClone(7));
    let previous = signal.try_peek_with(&runtime, |value| value.0).unwrap();
    let callbacks = Cell::new(0);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        signal.try_update_cloned(&runtime, |_| callbacks.set(callbacks.get() + 1))
    }));
    assert!(result.is_err());
    assert_eq!(callbacks.get(), 0);
    assert_eq!(previous, 7);
    assert_eq!(runtime.status(), RuntimeStatus::Poisoned);
    assert_unrestricted();
    runtime.shutdown().unwrap();
}

#[test]
fn partial_eq_is_user_code_with_the_same_pure_guard_as_custom_comparators() {
    struct GuardedEq(WeakRuntime, u32);
    impl PartialEq for GuardedEq {
        fn eq(&self, other: &Self) -> bool {
            let runtime = self.0.upgrade().unwrap();

            assert_eq!(runtime.create_root(), Err(RuntimeError::MutationForbidden));
            self.1 == other.1
        }
    }
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal(GuardedEq(runtime.downgrade(), 1))
        })
        .unwrap();
    signal
        .try_set(&runtime, GuardedEq(runtime.downgrade(), 2))
        .unwrap();
    assert_eq!(signal.try_with(&runtime, |value| value.1).unwrap(), 2);
}

struct DropFlag {
    value: u32,
    drops: Rc<Cell<usize>>,
    callback: Option<Box<dyn Fn()>>,
    panic: Option<&'static str>,
}

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        if let Some(callback) = &self.callback {
            callback()
        }
        if let Some(message) = self.panic {
            std::panic::panic_any(message)
        }
    }
}

#[test]
fn equal_candidate_drops_once_without_replacing_snapshot() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let drops = Rc::new(Cell::new(0));
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal_with(
                DropFlag {
                    value: 1,
                    drops: drops.clone(),
                    callback: None,
                    panic: None,
                },
                |a, b| a.value == b.value,
            )
        })
        .unwrap();
    let previous = signal
        .try_with(&runtime, |value| value as *const DropFlag as usize)
        .unwrap();
    signal
        .try_set(
            &runtime,
            DropFlag {
                value: 1,
                drops: drops.clone(),
                callback: None,
                panic: None,
            },
        )
        .unwrap();
    assert_eq!(drops.get(), 1);
    assert_eq!(
        previous,
        signal
            .try_with(&runtime, |value| value as *const DropFlag as usize)
            .unwrap()
    );
    runtime.shutdown().unwrap();
    assert_eq!(drops.get(), 2);
}

#[test]
fn comparator_panic_and_candidate_destructor_panic_preserve_first_panic() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let drops = Rc::new(Cell::new(0));
    let signal = runtime
        .with_owner(root, |runtime| {
            runtime.signal_with(
                DropFlag {
                    value: 1,
                    drops: drops.clone(),
                    callback: None,
                    panic: None,
                },
                |_, _| std::panic::panic_any("comparator"),
            )
        })
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        signal.try_set(
            &runtime,
            DropFlag {
                value: 2,
                drops: drops.clone(),
                callback: None,
                panic: Some("candidate drop"),
            },
        )
    }));
    let payload = result.unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"comparator"));
    assert_eq!(drops.get(), 1);
    assert_eq!(runtime.status(), RuntimeStatus::Poisoned);
    runtime.shutdown().unwrap();
    assert_eq!(drops.get(), 2);
}

#[test]
fn rejected_creation_drains_both_value_and_comparator_even_if_both_panic() {
    let runtime = Runtime::new();
    let drops = Rc::new(Cell::new(0));
    let capture = DropFlag {
        value: 0,
        drops: drops.clone(),
        callback: None,
        panic: Some("comparator drop"),
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.signal_with(
            DropFlag {
                value: 1,
                drops: drops.clone(),
                callback: None,
                panic: Some("value drop"),
            },
            move |_: &DropFlag, _: &DropFlag| {
                let _capture = &capture;
                false
            },
        )
    }));
    let payload = result.unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"comparator drop"));
    assert_eq!(drops.get(), 2);
    assert_eq!(runtime.node_count(), 0);
    assert_eq!(runtime.status(), RuntimeStatus::Poisoned);
}
