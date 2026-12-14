//! A callback lives in its node's allocation, or in a box of its own when its
//! captures are large, and leaves the node while it runs.
use std::{cell::Cell, rc::Rc};
use typed_runtime::{Handle, Runtime};

struct Drops(Rc<Cell<usize>>);
impl Drop for Drops {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

/// Runs an effect holding `N` words of captures twice, then disposes it from
/// inside its own callback, which keeps reading its captures afterwards.
fn dispose_during_run<const N: usize>() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let input = runtime.with_owner(root, |rt| rt.signal(0_u64)).unwrap();
    let drops = Rc::new(Cell::new(0));
    let own: Rc<Cell<Option<Handle<()>>>> = Rc::default();
    let seen = Rc::new(Cell::new(0));
    let (guard, handle, total) = (Drops(drops.clone()), own.clone(), seen.clone());
    let (count, words) = (drops.clone(), [1_u64; N]);
    let effect = runtime
        .with_owner(root, |rt| {
            rt.effect(move |rt| {
                let value = rt.get(input)?;
                if value == 2 {
                    rt.dispose(handle.get().unwrap())?;
                    // The node is gone, but its captures outlive the callback.
                    assert_eq!(count.get(), 0);
                }
                let _ = &guard;
                total.set(words.iter().sum::<u64>() + value);
                Ok(())
            })
        })
        .unwrap();
    own.set(Some(effect));
    for value in [0, 1] {
        runtime.set(input, value).unwrap();
        runtime.flush().unwrap();
        assert_eq!(seen.get(), N as u64 + value);
    }
    assert_eq!(drops.get(), 0);
    runtime.set(input, 2).unwrap();
    runtime.flush().unwrap();
    assert_eq!(seen.get(), N as u64 + 2);
    assert_eq!(drops.get(), 1);
    runtime.shutdown().unwrap();
    assert_eq!(drops.get(), 1);
}

#[test]
fn captures_inside_the_node_survive_its_disposal() {
    dispose_during_run::<1>();
}

#[test]
fn boxed_captures_survive_the_disposal_of_their_node() {
    dispose_during_run::<32>();
}
