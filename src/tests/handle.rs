use super::*;

use std::cell::Cell;

#[test]
fn explicit_clone_read_panics_poison_and_restore_guards() {
    struct PanicClone;
    impl Clone for PanicClone {
        fn clone(&self) -> Self {
            panic!("clone read panic");
        }
    }
    for peek in [false, true] {
        let rt = Runtime::new();
        let root = rt.create_root().unwrap();
        let signal = rt
            .with_owner(root, |rt| rt.signal_with(PanicClone, |_, _| true))
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if peek {
                signal.try_peek_cloned(&rt)
            } else {
                signal.try_get_cloned(&rt)
            }
        }));
        assert!(outcome.is_err());
        assert_eq!(rt.status(), crate::RuntimeStatus::Poisoned);
        assert_unrestricted();
        rt.shutdown().unwrap();
    }
}

#[test]
fn rejected_borrowed_read_releases_callback_captures_under_destructor_guard() {
    struct Capture(crate::WeakRuntime, Rc<Cell<usize>>);
    impl Drop for Capture {
        fn drop(&mut self) {
            self.1.set(self.1.get() + 1);
            let rt = self.0.upgrade().unwrap();
            assert_eq!(rt.create_root(), Err(RuntimeError::Reentrancy));
            panic!("capture drop");
        }
    }
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    let signal = rt.with_owner(root, |rt| rt.signal(7_u64)).unwrap();
    rt.dispose(root).unwrap();
    let drops = Rc::new(Cell::new(0));
    let capture = Capture(rt.downgrade(), drops.clone());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        signal.try_with(&rt, move |_| {
            drop(capture);
            panic!("callback must not run");
        })
    }));
    assert!(outcome.is_err());
    assert_eq!(drops.get(), 1);
    assert_eq!(rt.status(), crate::RuntimeStatus::Poisoned);
    assert_unrestricted();
    rt.shutdown().unwrap();
}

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
            assert_eq!(rt.dispose(root), Err(RuntimeError::Reentrancy));
            assert_eq!(
                rt.flush(Default::default()).err(),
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
    rt.dispose(root).unwrap();
    assert_eq!(owned.as_str(), "old");
    assert!(weak.upgrade().is_some());
    drop(owned);
    assert!(weak.upgrade().is_none());
}

#[test]
fn borrowed_callback_panic_releases_value_borrow_and_restores_capabilities() {
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    let signal = rt.with_owner(root, |rt| rt.signal(7)).unwrap();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || signal.try_with(&rt, |_| panic!("read panic"))
        ))
        .is_err()
    );
    assert_unrestricted();
    assert_eq!(rt.status(), crate::RuntimeStatus::Poisoned);
    // Teardown can acquire the value and release it after unwind.
    rt.shutdown().unwrap();
}
