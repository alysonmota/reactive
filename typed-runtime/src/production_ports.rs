// Ports of the previous runtime's unit tests, originally generated from its
// sources and now maintained by hand.
#![allow(clippy::clone_on_copy)] // Production errors are Clone, typed errors are also Copy.
use super::production_support::*;

mod handle {
    use super::*;
    #[test]
    fn borrowed_read_blocks_all_reactive_operations_including_foreign_runtime() {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let signal = rt.with_owner(root, |rt| rt.signal(7_u32)).unwrap();
        let other = Runtime::new();
        let other_root = other.create_root().unwrap();
        let foreign = other.with_owner(other_root, |rt| rt.signal(1)).unwrap();
        signal
            .try_with(&rt, |value| {
                assert_eq!(*value, 7);
                assert_eq!(signal.try_get_copy(&rt), Err(RuntimeError::Reentrancy));
                assert_eq!(foreign.try_get_copy(&other), Err(RuntimeError::Reentrancy));
                assert_eq!(signal.try_set(&rt, 9), Err(RuntimeError::Reentrancy));
                assert_eq!(rt.create_root(), Err(RuntimeError::Reentrancy));
                assert_eq!(rt.dispose_any(root), Err(RuntimeError::Reentrancy));
                assert_eq!(
                    rt.flush_with(Default::default()).err(),
                    Some(RuntimeError::Reentrancy)
                );
                assert_eq!(rt.shutdown(), Err(RuntimeError::Reentrancy));
            })
            .unwrap();
        signal.try_set(&rt, 8).unwrap();
        assert_eq!(signal.try_get_copy(&rt).unwrap(), 8);
        rt.verify_invariants().unwrap();
    }
    #[test]
    fn non_clone_signal_and_memo_can_be_borrowed_and_peek_does_not_track() {
        struct Value(u32);
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let input = rt
            .with_owner(root, |rt| rt.signal_with(Value(2), |a, b| a.0 == b.0))
            .unwrap();
        let peek = rt.with_owner(root, |rt| rt.signal(10)).unwrap();
        let calls = Rc::new(Cell::new(0));
        let captured = calls.clone();
        let memo = rt
            .with_owner(root, |rt| {
                rt.memo_with(
                    move |rt| {
                        captured.set(captured.get() + 1);
                        let value = input.try_with(rt, |value| value.0)?;
                        peek.try_peek_with(rt, |_| ())?;
                        Ok(Value(value * 2))
                    },
                    |a, b| a.0 == b.0,
                )
            })
            .unwrap();
        assert_eq!(memo.try_with(&rt, |value| value.0).unwrap(), 4);
        peek.try_set(&rt, 11).unwrap();
        assert_eq!(memo.try_peek_with(&rt, |value| value.0).unwrap(), 4);
        assert_eq!(calls.get(), 1);
        input.try_set(&rt, Value(3)).unwrap();
        assert_eq!(memo.try_with(&rt, |value| value.0).unwrap(), 6);
        assert_eq!(calls.get(), 2);
        rt.verify_invariants().unwrap();
    }
    #[test]
    fn explicit_shared_values_remain_alive_after_publication_and_disposal() {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let initial = Rc::new(String::from("old"));
        let weak = Rc::downgrade(&initial);
        let signal = rt.with_owner(root, |rt| rt.signal(initial)).unwrap();
        let owned = signal.try_get_cloned(&rt).unwrap();
        signal.try_set(&rt, Rc::new(String::from("new"))).unwrap();
        rt.dispose_any(root).unwrap();
        assert_eq!(owned.as_str(), "old");
        assert!(weak.upgrade().is_some());
        drop(owned);
        assert!(weak.upgrade().is_none());
    }
}

#[cfg(feature = "diagnostics")]
mod diagnostics {
    use super::*;
    #[test]
    fn counts_work_and_distinguishes_equality_cut_from_effect_execution() {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let signal = rt.with_owner(root, |rt| rt.signal(0)).unwrap();
        let memo = rt
            .with_owner(root, |rt| {
                rt.memo(move |rt| Ok(signal.try_get_copy(rt)? / 2))
            })
            .unwrap();
        rt.with_owner(root, |rt| {
            rt.effect(move |rt| {
                memo.try_get_copy(rt)?;
                Ok(())
            })
        })
        .unwrap();
        rt.flush_with(Default::default()).unwrap();
        let initial = rt.diagnostics().unwrap();
        assert_eq!((initial.nodes, initial.edges), (3, 2));
        assert_eq!(
            (
                initial.counters.memo_executions,
                initial.counters.effect_executions,
                initial.counters.rounds
            ),
            (1, 1, 1)
        );
        assert_eq!(rt.graph_snapshot().unwrap().nodes.len(), 3);
        rt.reset_diagnostic_counters().unwrap();
        signal.try_set(&rt, 1).unwrap();
        assert_eq!(rt.diagnostics().unwrap().pending_tickets, 1);
        rt.flush_with(Default::default()).unwrap();
        let cut = rt.diagnostics().unwrap();
        assert_eq!(
            (
                cut.counters.memo_executions,
                cut.counters.effect_executions,
                cut.counters.tickets_processed
            ),
            (1, 0, 1)
        );
        assert_eq!(cut.counters.source_checks, 1);
        assert_eq!(cut.counters.reconciliations, 1);
        rt.reset_diagnostic_counters().unwrap();
        signal.try_set(&rt, 1).unwrap();
        assert_eq!(
            rt.diagnostics().unwrap().counters,
            DiagnosticCounters::default()
        );
        rt.shutdown().unwrap();
        let closed = rt.diagnostics().unwrap();
        assert_eq!((closed.nodes, closed.owners, closed.edges), (0, 0, 0));
        assert!(rt.graph_snapshot().unwrap().nodes.is_empty());
    }
    #[test]
    fn isolated_work_does_not_visit_unrelated_computations() {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let input = rt.with_owner(root, |rt| rt.signal(0)).unwrap();
        let unrelated = rt.with_owner(root, |rt| rt.signal(0)).unwrap();
        for _ in 0..100 {
            let memo = rt
                .with_owner(root, |rt| rt.memo(move |rt| unrelated.try_get_copy(rt)))
                .unwrap();
            memo.try_get_copy(&rt).unwrap();
        }
        rt.reset_diagnostic_counters().unwrap();
        input.try_set(&rt, 1).unwrap();
        assert_eq!(
            rt.diagnostics().unwrap().counters,
            DiagnosticCounters::default()
        );
    }
}

mod effects {
    use super::*;
    fn setup() -> (Runtime, OwnerHandle) {
        pair()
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
            .flush_with(FlushOptions {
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
            .flush_with(FlushOptions {
                max_work: Some(0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!((report.outcome, report.rounds), (FlushOutcome::Yielded, 0));
        let report = runtime
            .flush_with(FlushOptions {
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
            .flush_with(FlushOptions {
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
                .flush_with(FlushOptions {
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
                .flush_with(FlushOptions {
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
                runtime.flush_with(Default::default()).unwrap_err(),
                RuntimeError::Reentrancy
            );
            assert_eq!(
                weak.upgrade()
                    .unwrap()
                    .flush_with(Default::default())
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
                    runtime.flush_with(Default::default()).unwrap_err(),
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
            runtime.dispose_any(captured.get().unwrap())?;
            runtime.effect(|_| Ok(()))?;
            Ok(())
        });
        let old = effect(&runtime, root, |_| panic!("obsolete Current must not run"));
        doomed.set(Some(old));
        let pending = effect(&runtime, root, |_| panic!("cancelled pending must not run"));
        runtime.dispose_any(pending).unwrap();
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
            runtime.dispose_any(captured.get().unwrap())?;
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
            runtime.dispose_any(root)?;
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
        let holder = Rc::new(Cell::new(None::<Memo<i32>>));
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
            runtime.flush_with(Default::default()).unwrap_err(),
            RuntimeError::RuntimeClosed
        );
    }
}

mod memos {
    use super::*;
    fn setup() -> (Runtime, OwnerHandle) {
        pair()
    }
    #[test]
    fn diamond_has_no_glitches_and_recomputes_each_node_once() {
        let (runtime, root) = setup();
        let input = signal(&runtime, root, 1);
        let calls = Rc::new(Cell::new(0));
        let left_calls = calls.clone();
        let left = memo(&runtime, root, move |runtime| {
            left_calls.set(left_calls.get() + 1);
            Ok(input.try_get_copy(runtime)? + 1)
        });
        let right_calls = calls.clone();
        let right = memo(&runtime, root, move |runtime| {
            right_calls.set(right_calls.get() + 1);
            Ok(input.try_get_copy(runtime)? * 2)
        });
        let sum = memo(&runtime, root, move |runtime| {
            Ok(left.try_get_copy(runtime)? + right.try_get_copy(runtime)?)
        });
        assert_eq!(sum.try_get_copy(&runtime).unwrap(), 4);
        assert_eq!(sources(&runtime, sum), [left.key, right.key]);
        input.try_set(&runtime, 2).unwrap();
        assert_eq!(sum.try_get_copy(&runtime).unwrap(), 7);
        assert_eq!(calls.get(), 4);
        runtime.verify_graph();
    }
    #[test]
    fn check_detects_source_value_changed_by_an_earlier_independent_lazy_read() {
        let (runtime, root) = setup();
        let input = signal(&runtime, root, 1);
        let inner = memo(&runtime, root, move |runtime| {
            Ok(input.try_get_copy(runtime)? * 2)
        });
        let outer = memo(&runtime, root, move |runtime| {
            Ok(inner.try_get_copy(runtime)? + 1)
        });
        assert_eq!(outer.try_get_copy(&runtime).unwrap(), 3);
        input.try_set(&runtime, 5).unwrap();
        assert_eq!(inner.try_peek_copy(&runtime).unwrap(), 10);
        assert_eq!(outer.try_get_copy(&runtime).unwrap(), 11);
        runtime.verify_graph();
    }
    #[test]
    fn high_fan_in_dedup_and_nested_readers_preserve_suspended_context() {
        let (runtime, root) = setup();
        let inputs: Vec<_> = (0..100)
            .map(|value| signal(&runtime, root, value))
            .collect();
        let inputs = Rc::new(inputs);
        let captured = inputs.clone();
        let inner = memo(&runtime, root, move |runtime| {
            let mut sum = 0;
            for input in captured.iter() {
                sum += input.try_get_copy(runtime)?;
                input.try_get_copy(runtime)?;
            }
            Ok(sum)
        });
        let captured = inputs.clone();
        let outer = memo(&runtime, root, move |runtime| {
            let mut sum = captured[0].try_get_copy(runtime)?;
            sum += inner.try_get_copy(runtime)?;
            for input in captured.iter() {
                sum += input.try_get_copy(runtime)?;
            }
            Ok(sum)
        });
        assert_eq!(outer.try_get_copy(&runtime).unwrap(), 9900);
        assert_eq!(sources(&runtime, inner).len(), 100);
        assert_eq!(sources(&runtime, outer).len(), 101);
        inputs[0].try_set(&runtime, 2).unwrap();
        assert_eq!(outer.try_get_copy(&runtime).unwrap(), 9906);
        runtime.verify_graph();
    }
    #[test]
    fn untrack_and_peek_suspend_only_external_tracking() {
        let (runtime, root) = setup();
        let input = signal(&runtime, root, 1);
        let trigger = signal(&runtime, root, 1);
        let inner = memo(&runtime, root, move |runtime| input.try_get_copy(runtime));
        let outer = memo(&runtime, root, move |runtime| {
            runtime.untrack(|runtime| inner.try_get_copy(runtime))?;
            inner.try_peek_copy(runtime)?;
            trigger.try_get_copy(runtime)
        });
        outer.try_get_copy(&runtime).unwrap();
        assert_eq!(sources(&runtime, inner), [input.key]);
        assert_eq!(sources(&runtime, outer), [trigger.key]);
        input.try_set(&runtime, 5).unwrap();
        assert_eq!(outer.try_get_copy(&runtime).unwrap(), 1);
        assert_eq!(inner.try_peek_copy(&runtime).unwrap(), 5);
        runtime.verify_graph();
    }
    #[test]
    fn dynamic_dependency_can_abandon_a_disposed_source() {
        let (runtime, root) = setup();
        let other_root = runtime.create_root().unwrap();
        let input = signal(&runtime, root, 1);
        let enabled = signal(&runtime, other_root, true);
        let chosen = memo(&runtime, other_root, move |runtime| {
            if enabled.try_get_copy(runtime)? {
                Ok(input.try_get_copy(runtime)?)
            } else {
                Ok(0)
            }
        });
        chosen.try_get_copy(&runtime).unwrap();
        enabled.try_set(&runtime, false).unwrap();
        runtime.dispose_any(root).unwrap();
        assert_eq!(chosen.try_get_copy(&runtime).unwrap(), 0);
        assert_eq!(sources(&runtime, chosen), [enabled.key]);
        runtime.verify_graph();
    }
    #[test]
    fn direct_and_indirect_cycles_are_explicit_and_poison_even_if_caught() {
        for indirect in [false, true] {
            let (runtime, root) = setup();
            let holder = Rc::new(Cell::new(None::<Memo<i32>>));
            let captured = holder.clone();
            let first = memo(&runtime, root, move |runtime| {
                let result = captured.get().unwrap().try_get_copy(runtime);
                if !indirect {
                    assert_eq!(result, Err(RuntimeError::Cycle));
                    return Ok(99);
                }
                result
            });
            let target = if indirect {
                memo(&runtime, root, move |runtime| first.try_get_copy(runtime))
            } else {
                first
            };
            holder.set(Some(target));
            let result = first.try_get_copy(&runtime);
            assert_eq!(
                result,
                Err(if indirect {
                    RuntimeError::Cycle
                } else {
                    RuntimeError::Poisoned
                })
            );
            assert_eq!(
                runtime.first_failure().as_deref(),
                Some(&RuntimeError::Cycle)
            );
            runtime.verify_graph();
            runtime.shutdown().unwrap();
        }
    }
    #[test]
    fn pure_compute_rejects_writes_creation_disposal_including_other_runtimes() {
        let (runtime, root) = setup();
        let input = signal(&runtime, root, 1);
        let (other, other_root) = setup();
        let external = signal(&other, other_root, 2);
        let weak = other.downgrade();
        let pure = memo(&runtime, root, move |runtime| {
            assert_eq!(input.try_set(runtime, 5), Err(RuntimeError::WriteForbidden));
            assert_eq!(runtime.signal(1), Err(RuntimeError::MutationForbidden));
            assert_eq!(
                runtime.dispose_any(root),
                Err(RuntimeError::MutationForbidden)
            );
            let other = weak.upgrade().unwrap();
            assert_eq!(
                external.try_set(&other, 3),
                Err(RuntimeError::WriteForbidden)
            );
            assert_eq!(
                external.try_get_copy(&other),
                Err(RuntimeError::WrongRuntime)
            );
            input.try_get_copy(runtime)
        });
        assert_eq!(pure.try_get_copy(&runtime).unwrap(), 1);
        assert_eq!(runtime.status(), RuntimeStatus::Healthy);
        assert_eq!(other.status(), RuntimeStatus::Healthy);
    }
    #[test]
    fn wrong_runtime_type_and_dead_handles_never_execute_compute() {
        let (runtime, root) = setup();
        let (other, _) = setup();
        let value = memo(&runtime, root, |_| -> Result<u32, RuntimeError> {
            panic!("must not execute")
        });
        assert_eq!(value.try_get_copy(&other), Err(RuntimeError::WrongRuntime));
        assert_eq!(
            forge::<_, String>(value).try_get_cloned(&runtime),
            Err(RuntimeError::TypeMismatch)
        );
        runtime.dispose_any(root).unwrap();
        assert_eq!(
            value.try_get_copy(&runtime),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    }
    #[test]
    fn infallible_adapter_supports_private_fn_mut_state_and_non_partial_eq_policy() {
        struct NoEq(u32);
        let (runtime, root) = setup();
        let input = signal(&runtime, root, 1);
        let value = runtime
            .with_owner(root, |runtime| {
                let mut cache = None;
                runtime.memo_infallible_with(
                    move |runtime| {
                        let input = input.try_get_copy(runtime).unwrap();
                        if cache.is_none_or(|(previous, _)| previous != input) {
                            cache = Some((input, input + 1));
                        }
                        NoEq(cache.unwrap().1)
                    },
                    |left, right| left.0 == right.0,
                )
            })
            .unwrap();
        assert_eq!(value.try_peek_with(&runtime, |value| value.0).unwrap(), 2);
        input.try_set(&runtime, 2).unwrap();
        assert_eq!(value.try_peek_with(&runtime, |value| value.0).unwrap(), 3);
        runtime.verify_graph();
    }
    #[test]
    fn checking_stops_at_first_changed_source_without_eagerly_updating_unused_branch() {
        let (runtime, root) = setup();
        let switch = signal(&runtime, root, true);
        let input = signal(&runtime, root, 1);
        let switch_memo = memo(&runtime, root, move |runtime| switch.try_get_copy(runtime));
        let calls = Rc::new(Cell::new(0));
        let captured = calls.clone();
        let expensive = memo(&runtime, root, move |runtime| {
            captured.set(captured.get() + 1);
            input.try_get_copy(runtime)
        });
        let outer = memo(&runtime, root, move |runtime| {
            if switch_memo.try_get_copy(runtime)? {
                Ok(expensive.try_get_copy(runtime)?)
            } else {
                Ok(0)
            }
        });
        outer.try_get_copy(&runtime).unwrap();
        switch.try_set(&runtime, false).unwrap();
        input.try_set(&runtime, 2).unwrap();
        assert_eq!(outer.try_get_copy(&runtime).unwrap(), 0);
        assert_eq!(calls.get(), 1);
        assert_eq!(sources(&runtime, outer), [switch_memo.key]);
        runtime.verify_graph();
    }
    #[test]
    fn randomized_dynamic_dag_matches_full_evaluation_reference() {
        let (runtime, root) = setup();
        let inputs: Vec<_> = (0..8).map(|value| signal(&runtime, root, value)).collect();
        let selectors: Vec<_> = (0..32).map(|_| signal(&runtime, root, false)).collect();
        let mut memos = Vec::new();
        let mut parents = Vec::new();
        let mut seed = 1234567_u64;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for (index, &selector) in selectors.iter().enumerate() {
            let a = random() % (inputs.len() + index);
            let b = random() % (inputs.len() + index);
            parents.push((a, b));
            let captured_memos: Vec<Memo<i32>> = memos.clone();
            let captured_inputs = inputs.clone();
            memos.push(memo(&runtime, root, move |runtime| {
                let parent = if selector.try_get_copy(runtime)? {
                    a
                } else {
                    b
                };
                let value = if parent < captured_inputs.len() {
                    captured_inputs[parent].try_get_copy(runtime)?
                } else {
                    captured_memos[parent - captured_inputs.len()].try_get_copy(runtime)?
                };
                Ok((value + index as i32) % 11)
            }));
        }
        for _ in 0..1000 {
            if random() % 2 == 0 {
                inputs[random() % inputs.len()]
                    .try_set(&runtime, (random() % 20) as i32)
                    .unwrap();
            } else {
                selectors[random() % selectors.len()]
                    .try_set(&runtime, random() % 2 == 0)
                    .unwrap();
            }
            let mut expected: Vec<_> = inputs
                .iter()
                .map(|input| input.try_peek_copy(&runtime).unwrap())
                .collect();
            for (index, &(a, b)) in parents.iter().enumerate() {
                let parent = if selectors[index].try_peek_copy(&runtime).unwrap() {
                    a
                } else {
                    b
                };
                expected.push((expected[parent] + index as i32) % 11);
            }
            // Read in arbitrary order: cached Clean sources and partially lazy
            // branches must agree with a naive complete topological evaluation.
            for _ in 0..4 {
                let index = random() % memos.len();
                assert_eq!(
                    memos[index].try_get_copy(&runtime).unwrap(),
                    expected[inputs.len() + index]
                );
            }
            runtime.verify_graph();
        }
    }
}

mod ownership {
    use super::*;
    fn setup() -> (Runtime, OwnerHandle) {
        pair()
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
                .map(|error| error.as_ref().clone())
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
            runtime.dispose_any(old_scope),
            Ok(DisposeOutcome::AlreadyDisposed)
        );
        runtime.dispose_any(effect).unwrap();
        assert_eq!(*log.borrow(), [0, 1]);
        assert_eq!(runtime.owner_count(), 1);
        assert_eq!(runtime.node_count(), 1);
        runtime.verify_graph();
    }
    #[test]
    fn empty_execution_scope_renews_generation_without_growing_arena() {
        let (runtime, root) = setup();
        let trigger = signal(&runtime, root, 0);
        let scope = Rc::new(Cell::new(None));
        let captured = scope.clone();
        runtime
            .with_owner(root, |runtime| {
                runtime.effect(move |runtime| {
                    trigger.try_get_copy(runtime)?;
                    captured.set(runtime.current_owner()?);
                    Ok(())
                })
            })
            .unwrap();
        flush(&runtime);
        let first = scope.get().unwrap();
        for value in 1..1000 {
            trigger.try_set(&runtime, value).unwrap();
            flush(&runtime);
            let current = scope.get().unwrap();
            assert_eq!(current.key.index, first.key.index);
            assert_eq!(runtime.owner_count(), 2);
            assert_eq!(
                runtime.dispose_any(first),
                Ok(DisposeOutcome::AlreadyDisposed)
            );
        }
        assert_ne!(scope.get().unwrap(), first);
        runtime.verify_graph();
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
        runtime.verify_graph();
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
                            runtime.flush_with(Default::default()).unwrap_err(),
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
        runtime.dispose_any(effect).unwrap();
        runtime.verify_graph();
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
                    runtime.dispose_any(doomed)?;
                    Ok(())
                })
            })
            .unwrap();
        runtime.dispose_any(root).unwrap();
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
                        runtime.dispose_any(holder.get().unwrap())?;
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
        runtime.verify_graph();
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
                        runtime.dispose_any(root)?;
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
            runtime.dispose_any(root),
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
        assert_eq!(
            runtime.dispose_any(root),
            Ok(DisposeOutcome::AlreadyDisposed)
        );
        runtime.shutdown().unwrap();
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
                    assert_eq!(
                        runtime.dispose_any(root),
                        Err(RuntimeError::MutationForbidden)
                    );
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
                runtime.dispose_any(root)?;
                assert_eq!(
                    runtime.on_cleanup(|_| panic!("dead owner")),
                    Err(RuntimeError::OwnerDisposed)
                );
                Ok(())
            })
            .unwrap();
        assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    }
}

mod scheduling {
    use super::*;
    fn setup() -> (Runtime, OwnerHandle, Signal<i32>) {
        let (r, o) = pair();
        let s = signal(&r, o, 0);
        (r, o, s)
    }
    fn install(rt: &Runtime) -> Rc<Cell<usize>> {
        let n = Rc::new(Cell::new(0));
        let c = n.clone();
        rt.install_hook(move |_| c.set(c.get() + 1)).unwrap();
        n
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
        runtime.flush_with(Default::default()).unwrap();
        assert!(!runtime.flush_notification_outstanding());
        input.try_set(&runtime, 100).unwrap();
        assert_eq!(calls.get(), 2);
        runtime.flush_with(Default::default()).unwrap();
        input.try_set(&runtime, 100).unwrap();
        assert_eq!(calls.get(), 2); // Equality cut.
    }
    #[test]
    fn batch_error_is_not_a_transaction_and_still_notifies_without_poison() {
        let (runtime, root, input) = setup();
        observe(&runtime, root, input);
        runtime.flush_with(Default::default()).unwrap();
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
            .install_hook(move |runtime| {
                assert_eq!(input.try_get_copy(runtime), Err(RuntimeError::Reentrancy));
                assert_eq!(input.try_set(runtime, 2), Err(RuntimeError::Reentrancy));
                assert_eq!(runtime.effect(|_| Ok(())), Err(RuntimeError::Reentrancy));
                assert_eq!(runtime.dispose_any(root), Err(RuntimeError::Reentrancy));
                assert_eq!(
                    runtime.flush_with(Default::default()).unwrap_err(),
                    RuntimeError::Reentrancy
                );
                assert_eq!(
                    runtime.clear_request_flush_hook(),
                    Err(RuntimeError::Reentrancy)
                );
                assert_eq!(runtime.install_hook(|_| ()), Err(RuntimeError::Reentrancy));
                assert_eq!(
                    runtime.rearm_flush_notification(),
                    Err(RuntimeError::Reentrancy)
                );
                assert_eq!(runtime.batch(|_| Ok(())), Err(RuntimeError::Reentrancy));
                let other = weak.upgrade().unwrap();
                assert_eq!(external.try_set(&other, 2), Err(RuntimeError::Reentrancy));
                assert_eq!(
                    other.flush_with(Default::default()).unwrap_err(),
                    RuntimeError::Reentrancy
                );
                assert!(runtime.flush_notification_outstanding());
            })
            .unwrap();
        observe(&runtime, root, input);
        assert_eq!(runtime.status(), RuntimeStatus::Healthy);
        assert_eq!(other.status(), RuntimeStatus::Healthy);
        assert_eq!(input.try_peek_copy(&runtime).unwrap(), 0);
        runtime.flush_with(Default::default()).unwrap();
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
        runtime.flush_with(Default::default()).unwrap();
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
            .flush_with(FlushOptions {
                max_rounds: 2,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(report.outcome, FlushOutcome::RoundLimit);
        assert_eq!(calls.get(), 2);
        let report = runtime
            .flush_with(FlushOptions {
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
        runtime.flush_with(Default::default()).unwrap();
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
        runtime.dispose_any(doomed).unwrap();
        assert_eq!(calls.get(), 1);
        runtime.dispose_any(root).unwrap();
        runtime.rearm_flush_notification().unwrap();
        assert_eq!(calls.get(), 1);
        assert!(!runtime.has_pending_effects());
        assert!(!runtime.flush_notification_outstanding());
    }
    #[test]
    fn update_notification_waits_for_the_entire_outer_operation() {
        let (runtime, root, input) = setup();
        observe(&runtime, root, input);
        runtime.flush_with(Default::default()).unwrap();
        let calls = install(&runtime);
        let result = input.try_update_cloned(&runtime, |_| {
            input.try_set(&runtime, 3).unwrap();
            assert_eq!(calls.get(), 0);
        });
        assert_eq!(result, Err(RuntimeError::UpdateConflict));
        assert_eq!(calls.get(), 1);
    }
    #[test]
    fn notifications_are_scheduler_requests_not_window_or_graphics_work() {
        let (runtime, root, input) = setup();
        let events = Rc::new(RefCell::new(Vec::new()));
        let captured = events.clone();
        runtime
            .install_hook(move |_| captured.borrow_mut().push("flush requested"))
            .unwrap();
        observe(&runtime, root, input);
        assert_eq!(*events.borrow(), ["flush requested"]);
        // The host handles the event later, after the hook returns.
        assert_eq!(
            runtime.flush_with(Default::default()).unwrap().outcome,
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
        other.flush_with(Default::default()).unwrap();
        // No global runtime registry: callbacks never synchronously notify a
        // foreign runtime under the outer thread's restricted capabilities.
        assert_eq!(calls.get(), 0);
        assert_eq!(memo.try_peek_copy(&runtime).unwrap(), 1);
        assert_eq!(calls.get(), 1);
        runtime.flush_with(Default::default()).unwrap();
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
            .install_hook(move |_| {
                let _capture = &capture;
                panic!("not an implicit final flush");
            })
            .unwrap();
        drop(runtime);
        assert_eq!(drops.get(), 1);
        assert_eq!(other.status(), RuntimeStatus::Healthy);
    }
}

mod signals {
    use super::*;
    fn setup<T: PartialEq + 'static>(v: T) -> (Runtime, OwnerHandle, Signal<T>) {
        let (r, o) = pair();
        let s = signal(&r, o, v);
        (r, o, s)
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
                runtime.dispose_any(root)?;
                assert_eq!(runtime.signal(1), Err(RuntimeError::OwnerDisposed));
                Ok(())
            })
            .unwrap();
        assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    }
    #[test]
    fn cloned_values_survive_later_writes_and_disposal() {
        let (runtime, root, signal) = setup(String::from("initial"));
        let initial = signal.try_get_cloned(&runtime).unwrap();
        assert_eq!(initial, signal.try_peek_cloned(&runtime).unwrap());
        signal.try_set(&runtime, String::from("new")).unwrap();
        let current = signal.try_get_cloned(&runtime).unwrap();
        assert_eq!(current.as_str(), "new");
        assert_eq!(initial.as_str(), "initial");
        assert_ne!(initial, current);
        assert_eq!(revisions(&runtime, signal), (1, 1));
        runtime.dispose_any(root).unwrap();
        assert_eq!(current.as_str(), "new");
        assert_eq!(
            signal.try_get_cloned(&runtime),
            Err(RuntimeError::InvalidHandle)
        );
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
    fn non_clone_non_partial_eq_values_support_explicit_policy_and_identity() {
        struct Document {
            revision: u64,
            points: Vec<u32>,
        }
        let runtime = Runtime::new();
        let root = runtime.create_root().unwrap();
        let signal = runtime
            .with_owner(root, |runtime| {
                runtime.signal_with(
                    Document {
                        revision: 0,
                        points: vec![1, 2],
                    },
                    |left, right| left.revision == right.revision,
                )
            })
            .unwrap();
        signal
            .try_set(
                &runtime,
                Document {
                    revision: 1,
                    points: vec![3, 4],
                },
            )
            .unwrap();
        assert!(
            signal
                .try_with(&runtime, |value| value.points == [3, 4])
                .unwrap()
        );
        assert_eq!(revisions(&runtime, signal), (1, 1));

        let document = Rc::new(Document {
            revision: 0,
            points: vec![],
        });
        let identity = runtime
            .with_owner(root, |runtime| {
                runtime.signal_with(document.clone(), Rc::ptr_eq)
            })
            .unwrap();
        let initial = identity.try_get_cloned(&runtime).unwrap();
        identity.try_set(&runtime, document).unwrap();
        assert!(Rc::ptr_eq(
            &initial,
            &identity.try_get_cloned(&runtime).unwrap()
        ));
        identity
            .try_set(
                &runtime,
                Rc::new(Document {
                    revision: 0,
                    points: vec![],
                }),
            )
            .unwrap();
        assert_eq!(revisions(&runtime, identity), (1, 1));
    }
    #[test]
    fn float_policies_are_explicit_nan_signed_zero_and_tolerance() {
        let (runtime, root, nan) = setup(f64::NAN);
        nan.try_set(&runtime, f64::NAN).unwrap();
        assert_eq!(revisions(&runtime, nan), (1, 1));
        let zero = runtime
            .with_owner(root, |runtime| runtime.signal(0.0_f64))
            .unwrap();
        zero.try_set(&runtime, -0.0).unwrap();
        assert_eq!(revisions(&runtime, zero), (0, 0));
        assert_eq!(
            zero.try_get_copy(&runtime).unwrap().to_bits(),
            0.0_f64.to_bits()
        );

        let bits = runtime
            .with_owner(root, |runtime| {
                runtime.signal_with(f64::NAN, |left, right| left.to_bits() == right.to_bits())
            })
            .unwrap();
        bits.try_set(&runtime, f64::NAN).unwrap();
        assert_eq!(revisions(&runtime, bits), (0, 0));
        bits.try_set(&runtime, 0.0).unwrap();
        bits.try_set(&runtime, -0.0).unwrap();
        assert_eq!(revisions(&runtime, bits), (2, 2));

        let tolerance = runtime
            .with_owner(root, |runtime| {
                runtime.signal_with(1.0_f64, |left, right| (left - right).abs() < 0.1)
            })
            .unwrap();
        tolerance.try_set(&runtime, 1.05).unwrap();
        assert_eq!(tolerance.try_get_copy(&runtime).unwrap(), 1.0);
        let exact = runtime
            .with_owner(root, |runtime| runtime.signal(1.0_f64))
            .unwrap();
        exact.try_set(&runtime, 1.05).unwrap();
        assert_eq!(exact.try_get_copy(&runtime).unwrap(), 1.05);
    }
    #[test]
    fn wrong_runtime_and_disposed_handles_reject_all_access_without_callbacks() {
        let (runtime, root, signal) = setup(1_u32);
        let other = Runtime::new();
        assert_eq!(signal.try_get_copy(&other), Err(RuntimeError::WrongRuntime));
        assert_eq!(
            signal.try_peek_copy(&other),
            Err(RuntimeError::WrongRuntime)
        );
        assert_eq!(signal.try_set(&other, 2), Err(RuntimeError::WrongRuntime));
        assert_eq!(
            signal.try_update_cloned(&other, |_| panic!("must not run")),
            Err(RuntimeError::WrongRuntime)
        );
        runtime.dispose_any(root).unwrap();
        let new_root = runtime.create_root().unwrap();
        let new = runtime
            .with_owner(new_root, |runtime| runtime.signal(9_u32))
            .unwrap();
        assert_eq!(signal.key.index, new.key.index);
        assert_eq!(
            signal.try_get_copy(&runtime),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(
            signal.try_peek_copy(&runtime),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(
            signal.try_set(&runtime, 2),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(
            signal.try_update_cloned(&runtime, |_| panic!("must not run")),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(new.try_get_copy(&runtime).unwrap(), 9);
        assert_eq!(other.status(), RuntimeStatus::Healthy);
        assert_eq!(runtime.status(), RuntimeStatus::Healthy);
    }
    #[test]
    fn update_works_with_equality_cut_and_reentrant_equal_write_is_not_a_conflict() {
        let (runtime, _, signal) = setup(7_u32);
        let snapshot = signal.try_get_copy(&runtime).unwrap();
        signal.try_update_cloned(&runtime, |_| {}).unwrap();
        assert_eq!(snapshot, signal.try_get_copy(&runtime).unwrap());
        signal
            .try_update_cloned(&runtime, |value| {
                signal.try_set(&runtime, 7).unwrap();
                *value += 1;
            })
            .unwrap();
        assert_eq!(signal.try_get_copy(&runtime).unwrap(), 8);
        assert_eq!(revisions(&runtime, signal), (1, 1));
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
    #[test]
    fn update_detects_change_back_to_initial_value_by_revision_not_value() {
        let (runtime, _, signal) = setup(0_u32);
        let result = signal.try_update_cloned(&runtime, |value| {
            signal.try_set(&runtime, 1).unwrap();
            signal.try_set(&runtime, 0).unwrap();
            *value = 2;
        });
        assert_eq!(result, Err(RuntimeError::UpdateConflict));
        assert_eq!(signal.try_get_copy(&runtime).unwrap(), 0);
        assert_eq!(revisions(&runtime, signal), (2, 2));
    }
    #[test]
    fn update_disposal_and_reuse_cannot_commit_to_the_new_occupant() {
        let (runtime, root, signal) = setup(1_u32);
        let replacement = Cell::new(None);
        let result = signal.try_update_cloned(&runtime, |value| {
            runtime.dispose_any(root).unwrap();
            let new_root = runtime.create_root().unwrap();
            let new = runtime
                .with_owner(new_root, |runtime| runtime.signal(9_u32))
                .unwrap();
            replacement.set(Some(new));
            *value = 2;
        });
        assert_eq!(result, Err(RuntimeError::InvalidHandle));
        let new = replacement.get().unwrap();
        assert_eq!(signal.key.index, new.key.index);
        assert_eq!(new.try_get_copy(&runtime).unwrap(), 9);
    }
    #[test]
    fn poisoned_or_closed_runtime_rejects_reads_and_writes_before_user_callbacks() {
        let (runtime, _, signal) = setup(1_u32);
        runtime.record_failure(RuntimeError::CallbackFailed("failure"));
        assert_eq!(signal.try_get_copy(&runtime), Err(RuntimeError::Poisoned));
        assert_eq!(signal.try_peek_copy(&runtime), Err(RuntimeError::Poisoned));
        assert_eq!(signal.try_set(&runtime, 2), Err(RuntimeError::Poisoned));
        assert_eq!(
            signal.try_update_cloned(&runtime, |_| panic!("must not run")),
            Err(RuntimeError::Poisoned)
        );
        let (closed, _, closed_signal) = setup(1_u32);
        closed.shutdown().unwrap();
        assert_eq!(
            closed_signal.try_peek_copy(&closed),
            Err(RuntimeError::RuntimeClosed)
        );
        assert_eq!(
            closed_signal.try_set(&closed, 2),
            Err(RuntimeError::RuntimeClosed)
        );
    }
}

mod verification {
    use super::*;
    #[test]
    fn verifies_dynamic_edges_queue_disposal_and_poison_teardown() {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let (branch, a, b) = rt
            .with_owner(root, |rt| {
                Ok((rt.signal(true)?, rt.signal(1)?, rt.signal(2)?))
            })
            .unwrap();
        let memo = rt
            .with_owner(root, |rt| {
                rt.memo(move |rt| {
                    if branch.try_get_copy(rt)? {
                        Ok(a.try_get_copy(rt)?)
                    } else {
                        Ok(b.try_get_copy(rt)?)
                    }
                })
            })
            .unwrap();
        rt.with_owner(root, |rt| {
            rt.effect(move |rt| {
                memo.try_get_copy(rt)?;
                Ok(())
            })
        })
        .unwrap();
        for i in 0..100 {
            rt.verify_invariants().unwrap();
            branch.try_set(&rt, i % 2 == 0).unwrap();
            a.try_set(&rt, i).unwrap();
            b.try_set(&rt, i + 1).unwrap();
            rt.verify_invariants().unwrap();
            rt.flush_with(Default::default()).unwrap();
            rt.verify_invariants().unwrap();
        }
        let effect = rt
            .with_owner(root, |rt| {
                rt.effect(|_| Err(RuntimeError::CallbackFailed("test")))
            })
            .unwrap();
        rt.flush_with(Default::default()).unwrap();
        rt.verify_invariants().unwrap();
        rt.dispose_any(effect).unwrap();
        rt.verify_invariants().unwrap();
        rt.shutdown().unwrap();
        rt.verify_invariants().unwrap();
    }
}

mod runtime {
    use super::*;
    #[test]
    fn independent_runtimes_have_distinct_identity_and_same_slot_is_not_enough() {
        let a = Runtime::new();
        let b = Runtime::new();
        let owner_a = a.create_root().unwrap();
        let owner_b = b.create_root().unwrap();
        assert_eq!(owner_a.key, owner_b.key);
        assert_ne!(owner_a.runtime, owner_b.runtime);
        assert_eq!(owner_a.validate(&b), Err(RuntimeError::WrongRuntime));
        assert_eq!(b.create_owner(owner_a), Err(RuntimeError::WrongRuntime));
        assert_eq!(b.dispose_any(owner_a), Err(RuntimeError::WrongRuntime));
        assert_eq!(a.owner_count(), 1);
        assert_eq!(b.owner_count(), 1);
        let signal = stored_signal(&a, owner_a, 7_u32);
        assert_eq!(signal.validate(&b), Err(RuntimeError::WrongRuntime));
        assert_eq!(b.status(), RuntimeStatus::Healthy);
    }
    #[test]
    fn cloning_facade_shares_storage_but_copying_handles_does_not_own_nodes() {
        let runtime = Runtime::new();
        let cloned = runtime.clone();
        let root = runtime.create_root().unwrap();
        let handle = stored_signal(&runtime, root, 7_u32);
        let copy = handle;
        assert_eq!(copy, handle);
        drop(runtime);
        assert_eq!(copy.validate(&cloned), Ok(()));
        assert_eq!(cloned.dispose_any(root), Ok(DisposeOutcome::Disposed));
        assert_eq!(copy.validate(&cloned), Err(RuntimeError::InvalidHandle));
    }
    #[test]
    fn weak_facade_does_not_extend_runtime_lifetime() {
        let weak = {
            let runtime = Runtime::new();
            let weak = runtime.downgrade();
            assert!(weak.upgrade().is_some());
            weak
        };
        assert!(weak.upgrade().is_none());
    }
    #[test]
    fn subtree_disposal_is_idempotent_and_preserves_other_roots() {
        let runtime = Runtime::new();
        let root = runtime.create_root().unwrap();
        let child = runtime.create_owner(root).unwrap();
        let grandchild = runtime.create_owner(child).unwrap();
        let sibling = runtime.create_owner(root).unwrap();
        let other_root = runtime.create_root().unwrap();
        let root_signal = stored_signal(&runtime, root, 1_u32);
        let child_signal = stored_signal(&runtime, child, 2_u32);
        let grandchild_signal = stored_signal(&runtime, grandchild, 3_u32);
        let sibling_signal = stored_signal(&runtime, sibling, 4_u32);
        assert_eq!(runtime.dispose_any(child), Ok(DisposeOutcome::Disposed));
        assert_eq!(
            runtime.dispose_any(child),
            Ok(DisposeOutcome::AlreadyDisposed)
        );
        assert_eq!(
            child_signal.validate(&runtime),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(
            grandchild_signal.validate(&runtime),
            Err(RuntimeError::InvalidHandle)
        );
        assert_eq!(root_signal.validate(&runtime), Ok(()));
        assert_eq!(sibling_signal.validate(&runtime), Ok(()));
        assert_eq!(other_root.validate(&runtime), Ok(()));
        assert_eq!(runtime.owner_count(), 3);
        assert_eq!(runtime.node_count(), 2);
        // Sibling's parent back-index was repaired by swap_remove.
        runtime.dispose_any(sibling).unwrap();
        runtime.dispose_any(root).unwrap();
        assert_eq!(runtime.owner_count(), 1);
        assert_eq!(runtime.node_count(), 0);
        assert_eq!(other_root.validate(&runtime), Ok(()));
    }
    #[test]
    fn effect_disposal_repairs_owner_node_back_index() {
        let runtime = Runtime::new();
        let root = runtime.create_root().unwrap();
        let first = stored_effect(&runtime, root);
        let second = stored_effect(&runtime, root);
        let third = stored_effect(&runtime, root);
        runtime.dispose_any(first).unwrap();
        runtime.dispose_any(third).unwrap();
        assert_eq!(second.validate(&runtime), Ok(()));
        assert_eq!(
            runtime.dispose_any(first),
            Ok(DisposeOutcome::AlreadyDisposed)
        );
        runtime.dispose_any(root).unwrap();
        assert_eq!(runtime.node_count(), 0);
    }
    #[test]
    fn shutdown_closes_all_roots_and_is_idempotent() {
        let runtime = Runtime::new();
        let first = runtime.create_root().unwrap();
        let second = runtime.create_root().unwrap();
        stored_signal(&runtime, first, 1_u32);
        stored_memo(&runtime, second);
        runtime.shutdown().unwrap();
        runtime.shutdown().unwrap();
        assert_eq!(runtime.node_count(), 0);
        assert_eq!(runtime.owner_count(), 0);
        assert_eq!(runtime.status(), RuntimeStatus::Closed);
        assert_eq!(runtime.create_root(), Err(RuntimeError::RuntimeClosed));
        assert_eq!(first.validate(&runtime), Err(RuntimeError::RuntimeClosed));
        assert_eq!(
            runtime.dispose_any(first),
            Ok(DisposeOutcome::AlreadyDisposed)
        );
    }
    #[test]
    fn deep_owner_tree_disposal_is_iterative() {
        let runtime = Runtime::new();
        let root = runtime.create_root().unwrap();
        let mut owner = root;
        for _ in 0..10_000 {
            owner = runtime.create_owner(owner).unwrap();
        }
        assert_eq!(runtime.owner_depth(owner), Ok(10_000));
        runtime.dispose_any(root).unwrap();
        assert_eq!(runtime.owner_count(), 0);
    }
}
