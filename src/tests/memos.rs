use super::*;

use std::cell::Cell;

fn setup() -> (Runtime, OwnerHandle) {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    (runtime, root)
}

fn signal<T: PartialEq + 'static>(runtime: &Runtime, root: OwnerHandle, value: T) -> Signal<T> {
    runtime
        .with_owner(root, |runtime| runtime.signal(value))
        .unwrap()
}

fn memo<T: PartialEq + 'static>(
    runtime: &Runtime,
    root: OwnerHandle,
    compute: impl FnMut(&Runtime) -> Result<T, RuntimeError> + 'static,
) -> Memo<T> {
    runtime
        .with_owner(root, |runtime| runtime.memo(compute))
        .unwrap()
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
    runtime.verify_invariants().unwrap();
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
        runtime.verify_invariants().unwrap();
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
        assert_eq!(runtime.dispose(root), Err(RuntimeError::MutationForbidden));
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
    runtime.verify_invariants().unwrap();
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
        runtime.verify_invariants().unwrap();
    }
}
