//! Stage 8 regressions and a deterministic, independent observable-state model.
//! Test-only: no production fields, dependencies, or instrumentation.
use super::*;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

fn flush(rt: &Runtime) -> crate::FlushReport {
    let report = rt.flush(Default::default()).unwrap();
    assert_eq!(report.outcome, FlushOutcome::Stabilized);
    rt.verify_invariants().unwrap();
    report
}

#[test]
fn newly_read_memo_recomputed_before_effect_completion_uses_first_revision() {
    for (write, expected_calls) in [(2, 2), (3, 1)] {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let input = rt.with_owner(root, |rt| rt.signal(1)).unwrap();
        let memo = rt
            .with_owner(root, |rt| {
                rt.memo(move |rt| Ok(input.try_get_copy(rt)? % 2))
            })
            .unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let captured = seen.clone();
        rt.with_owner(root, |rt| {
            rt.effect(move |rt| {
                let before = memo.try_get_copy(rt)?;
                input.try_set(rt, write)?;
                let after = memo.try_get_copy(rt)?;
                captured.borrow_mut().push((before, after));
                Ok(())
            })
        })
        .unwrap();
        let report = flush(&rt);
        // First-read freshness was invalidated in both cases: a second round
        // consumes its Check ticket, but equality cuts the extra callback.
        assert_eq!((report.callbacks, report.rounds), (expected_calls, 2));
        assert_eq!(report.processed_effects, 2);
        assert_eq!(seen.borrow()[0], (1, write % 2));
        if write == 2 {
            assert_eq!(seen.borrow()[1], (0, 0));
        }
        assert!(!rt.has_pending_effects());
    }
}

#[test]
fn equality_cuts_at_multiple_depths_preserve_snapshots_and_skip_downstream() {
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    let input = rt.with_owner(root, |rt| rt.signal(1)).unwrap();
    let counts = Rc::new([const { Cell::new(0) }; 4]);
    let captured = counts.clone();
    let first = rt
        .with_owner(root, |rt| {
            rt.memo(move |rt| {
                captured[0].set(captured[0].get() + 1);
                Ok(input.try_get_copy(rt)? % 4)
            })
        })
        .unwrap();
    let captured = counts.clone();
    let second = rt
        .with_owner(root, |rt| {
            rt.memo(move |rt| {
                captured[1].set(captured[1].get() + 1);
                Ok(first.try_get_copy(rt)? % 2)
            })
        })
        .unwrap();
    let captured = counts.clone();
    let last = rt
        .with_owner(root, |rt| {
            rt.memo(move |rt| {
                captured[2].set(captured[2].get() + 1);
                Ok(second.try_get_copy(rt)? + 1)
            })
        })
        .unwrap();
    let captured = counts.clone();
    rt.with_owner(root, |rt| {
        rt.effect(move |rt| {
            last.try_get_copy(rt)?;
            captured[3].set(captured[3].get() + 1);
            Ok(())
        })
    })
    .unwrap();
    flush(&rt);
    let first_snapshot = first.try_peek_copy(&rt).unwrap();
    let second_snapshot = second.try_peek_copy(&rt).unwrap();
    for (value, expected) in [
        (5, [2, 1, 1, 1]),
        (5, [2, 1, 1, 1]),
        (3, [3, 2, 1, 1]),
        (2, [4, 3, 2, 2]),
    ] {
        input.try_set(&rt, value).unwrap();
        flush(&rt);
        assert_eq!(counts.each_ref().map(Cell::get), expected);
        if value == 5 {
            assert_eq!(first_snapshot, first.try_peek_copy(&rt).unwrap());
        }
        if value == 3 {
            assert_eq!(second_snapshot, second.try_peek_copy(&rt).unwrap());
        }
    }
    assert_eq!(last.try_get_copy(&rt).unwrap(), 1);
}

#[test]
fn same_depth_effects_keep_creation_order_when_reenqueued_in_reverse() {
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    let signals: Vec<_> = (0..3)
        .map(|_| rt.with_owner(root, |rt| rt.signal(0)).unwrap())
        .collect();
    let seen = Rc::new(RefCell::new(Vec::new()));
    for (i, &signal) in signals.iter().enumerate() {
        let seen = seen.clone();
        rt.with_owner(root, |rt| {
            rt.effect(move |rt| {
                signal.try_get_copy(rt)?;
                seen.borrow_mut().push(i);
                Ok(())
            })
        })
        .unwrap();
    }
    flush(&rt);
    for value in 1..=3 {
        seen.borrow_mut().clear();
        for signal in signals.iter().rev() {
            signal.try_set(&rt, value).unwrap();
        }
        let report = flush(&rt);
        assert_eq!((report.rounds, report.callbacks), (1, 3));
        assert_eq!(*seen.borrow(), [0, 1, 2]);
    }
}

/// No dependency graph or scheduler algorithm here: only published derived
/// value revisions and the last revision observed by a passive effect.
#[derive(Default)]
struct Model {
    branch: bool,
    a: u64,
    b: u64,
    cached: Option<u64>,
    revision: u64,
    consumed: Option<u64>,
    observed: Option<u64>,
    calls: usize,
}

impl Model {
    fn read(&mut self) -> u64 {
        let value = if self.branch { self.a } else { self.b } / 2;
        if self.cached != Some(value) {
            self.cached = Some(value);
            self.revision += 1;
        }
        value
    }
    fn flush(&mut self) -> usize {
        let value = self.read();
        if self.consumed == Some(self.revision) {
            return 0;
        }
        self.consumed = Some(self.revision);
        self.observed = Some(value);
        self.calls += 1;
        1
    }
}

struct Actual {
    root: OwnerHandle,
    branch: Signal<bool>,
    a: Signal<u64>,
    b: Signal<u64>,
    memo: Memo<u64>,
    effect: EffectHandle,
    observed: Rc<Cell<Option<u64>>>,
    calls: Rc<Cell<usize>>,
}

impl Actual {
    fn new(rt: &Runtime) -> Self {
        let root = rt.create_root().unwrap();
        rt.with_owner(root, |rt| {
            let branch = rt.signal(false)?;
            let a = rt.signal(0)?;
            let b = rt.signal(0)?;
            let memo = rt.memo(move |rt| {
                Ok(if branch.try_get_copy(rt)? {
                    a.try_get_copy(rt)?
                } else {
                    b.try_get_copy(rt)?
                } / 2)
            })?;
            let observed = Rc::new(Cell::new(None));
            let calls = Rc::new(Cell::new(0));
            let (output, count) = (observed.clone(), calls.clone());
            let effect = rt.effect(move |rt| {
                output.set(Some(memo.try_get_copy(rt)?));
                count.set(count.get() + 1);
                Ok(())
            })?;
            Ok(Self {
                root,
                branch,
                a,
                b,
                memo,
                effect,
                observed,
                calls,
            })
        })
        .unwrap()
    }
}

fn random(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

#[test]
fn randomized_reads_writes_branches_flush_and_disposal_match_reference_model() {
    for initial_seed in 1..=32 {
        let rt = Runtime::new();
        let mut seed = initial_seed;
        let mut graphs: Vec<Option<(Actual, Model)>> = (0..8)
            .map(|_| Some((Actual::new(&rt), Model::default())))
            .collect();
        let mut stale = Vec::new();
        for step in 0..1000 {
            let index = (random(&mut seed) % graphs.len() as u64) as usize;
            let operation = random(&mut seed) % 10;
            let value = random(&mut seed) % 16;
            if operation == 8 {
                if let Some((actual, _)) = graphs[index].take() {
                    let calls = actual.calls.get();
                    rt.dispose(actual.root).unwrap();
                    assert_eq!(rt.dispose(actual.root), Ok(DisposeOutcome::AlreadyDisposed));
                    stale.push((actual, calls));
                } else {
                    graphs[index] = Some((Actual::new(&rt), Model::default()));
                }
            } else if operation >= 6 && operation != 9 {
                let expected: usize = graphs
                    .iter_mut()
                    .flatten()
                    .map(|(_, model)| model.flush())
                    .sum();
                let report = flush(&rt);
                assert_eq!(
                    report.callbacks, expected,
                    "seed={initial_seed}, step={step}"
                );
                assert!(!report.has_pending_effects);
            } else if let Some((actual, model)) = &mut graphs[index] {
                match operation {
                    0 | 1 => {
                        actual.a.try_set(&rt, value).unwrap();
                        model.a = value;
                    }
                    2 => {
                        actual.b.try_set(&rt, value).unwrap();
                        model.b = value;
                    }
                    3 => {
                        model.branch = value.is_multiple_of(2);
                        actual.branch.try_set(&rt, model.branch).unwrap();
                    }
                    4 => assert_eq!(
                        actual.memo.try_get_copy(&rt).unwrap(),
                        model.read(),
                        "seed={initial_seed}, step={step}"
                    ),
                    5 => assert_eq!(
                        rt.untrack(|rt| actual.memo.try_peek_copy(rt)).unwrap(),
                        model.read(),
                        "seed={initial_seed}, step={step}"
                    ),
                    9 => {
                        rt.batch(|rt| {
                            actual.a.try_set(rt, value)?;
                            actual.b.try_set(rt, value + 1)?;
                            Ok(())
                        })
                        .unwrap();
                        model.a = value;
                        model.b = value + 1;
                    }
                    _ => unreachable!(),
                }
                assert_eq!(actual.a.try_peek_copy(&rt).unwrap(), model.a);
                assert_eq!(actual.b.try_peek_copy(&rt).unwrap(), model.b);
            }
            rt.verify_invariants()
                .unwrap_or_else(|error| panic!("seed={initial_seed}, step={step}: {error}"));
            for (actual, model) in graphs.iter().flatten() {
                assert_eq!(
                    actual.calls.get(),
                    model.calls,
                    "seed={initial_seed}, step={step}"
                );
                assert_eq!(
                    actual.observed.get(),
                    model.observed,
                    "seed={initial_seed}, step={step}"
                );
            }
            if let Some((dead, calls)) = stale.last() {
                assert_eq!(
                    dead.memo.try_get_copy(&rt),
                    Err(RuntimeError::InvalidHandle)
                );
                assert_eq!(dead.a.try_set(&rt, value), Err(RuntimeError::InvalidHandle));
                assert_eq!(rt.dispose(dead.effect), Ok(DisposeOutcome::AlreadyDisposed));
                assert_eq!(dead.calls.get(), *calls);
            }
        }
        let expected: usize = graphs
            .iter_mut()
            .flatten()
            .map(|(_, model)| model.flush())
            .sum();
        assert_eq!(flush(&rt).callbacks, expected);
        rt.shutdown().unwrap();
        rt.verify_invariants().unwrap();
        assert_eq!((rt.node_count(), rt.owner_count()), (0, 0));
        assert!(
            stale
                .iter()
                .all(|(actual, calls)| actual.calls.get() == *calls)
        );
    }
}

#[test]
fn local_errors_are_recoverable_but_caught_evaluation_errors_never_clear_poison() {
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    let signal = rt.with_owner(root, |rt| rt.signal(1)).unwrap();
    let other = Runtime::new();
    assert_eq!(signal.try_get_copy(&other), Err(RuntimeError::WrongRuntime));
    assert_eq!(
        rt.batch::<()>(|_| Err(RuntimeError::CallbackFailed("local"))),
        Err(RuntimeError::CallbackFailed("local"))
    );
    assert_eq!(rt.status(), RuntimeStatus::Healthy);
    let bad = rt
        .with_owner(root, |rt| {
            rt.memo::<i32>(|_| Err(RuntimeError::CallbackFailed("compute")))
        })
        .unwrap();
    assert_eq!(
        bad.try_get_copy(&rt),
        Err(RuntimeError::CallbackFailed("compute"))
    );
    assert_eq!(rt.status(), RuntimeStatus::Poisoned);
    assert_eq!(signal.try_get_copy(&rt), Err(RuntimeError::Poisoned));
    assert_eq!(signal.try_set(&rt, 2), Err(RuntimeError::Poisoned));
    assert_eq!(
        rt.flush(FlushOptions::default()).unwrap_err(),
        RuntimeError::Poisoned
    );
    rt.verify_invariants().unwrap();
    rt.shutdown().unwrap();
    assert_eq!(
        rt.first_failure().as_deref(),
        Some(&RuntimeError::CallbackFailed("compute"))
    );
}
