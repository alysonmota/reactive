//! A clean read delivers a flush request that is still owed to the host, and
//! is silent when no effect is waiting.
use std::{cell::Cell, rc::Rc};
use typed_runtime::Runtime;

#[test]
fn a_clean_read_delivers_the_request_deferred_by_a_foreign_write() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let input = runtime.with_owner(root, |rt| rt.signal(0_u64)).unwrap();
    let untouched = runtime.with_owner(root, |rt| rt.signal(7_u64)).unwrap();
    runtime
        .with_owner(root, |rt| rt.effect(move |rt| rt.get(input).map(drop)))
        .unwrap();
    runtime.flush().unwrap();
    let requests = Rc::new(Cell::new(0));
    let count = requests.clone();
    runtime
        .set_request_flush_hook(Some(move |_: &Runtime| count.set(count.get() + 1)))
        .unwrap();

    assert_eq!(runtime.get(untouched), Ok(7));
    assert_eq!(requests.get(), 0);

    // An effect of another runtime may write this one, but cannot notify it.
    let other = Runtime::new();
    let other_root = other.create_root().unwrap();
    let target = runtime.clone();
    other
        .with_owner(other_root, |rt| rt.effect(move |_| target.set(input, 1)))
        .unwrap();
    other.flush().unwrap();
    assert!(runtime.has_pending_effects());
    assert_eq!(requests.get(), 0);

    assert_eq!(runtime.get(untouched), Ok(7));
    assert_eq!(requests.get(), 1);
    assert_eq!(runtime.get(untouched), Ok(7));
    assert_eq!(requests.get(), 1);
}
