//! Contract tests of the public API.

use crate::*;
use std::{cell::Cell, rc::Rc, time::Instant};

fn check_queue(rt: &Runtime) {
    rt.verify_invariants().unwrap();
}

/// Observes that no capability restriction leaked out of a finished callback.
fn assert_unrestricted() {
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    rt.with_owner(root, |rt| rt.signal(0)?.try_set(rt, 1))
        .unwrap();
}

fn stored_signal<T: 'static>(rt: &Runtime, owner: OwnerHandle, value: T) -> Signal<T> {
    rt.with_owner(owner, |rt| rt.signal_with(value, |_, _| false))
        .unwrap()
}

fn stored_memo(rt: &Runtime, owner: OwnerHandle) -> Memo<u32> {
    rt.with_owner(owner, |rt| rt.memo(|_| Ok(42))).unwrap()
}

fn stored_effect(rt: &Runtime, owner: OwnerHandle) -> EffectHandle {
    rt.with_owner(owner, |rt| rt.effect(|_| Ok(()))).unwrap()
}

mod conformance;
#[cfg(feature = "diagnostics")]
mod diagnostics;
mod effects;
mod handle;
mod memos;
mod ownership;
mod runtime;
mod scheduling;
mod signals;
mod verification;
