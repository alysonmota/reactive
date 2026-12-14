//! The one-kernel write of a primitive signal must behave like the general
//! path, which a custom comparator selects.
use std::{cell::Cell, rc::Rc};
use typed_runtime::{Error, FlushOptions, Handle, Runtime};

/// Every observable result of the same script over one signal.
fn observe(signal: impl Fn(&Runtime) -> Handle<u64>) -> Vec<String> {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let mut seen = Vec::new();
    let (input, child, scoped) = runtime
        .with_owner(root, |rt| {
            let input = signal(rt);
            let child = rt.create_owner(root)?;
            let scoped = rt.with_owner(child, |rt| Ok(signal(rt)))?;
            Ok((input, child, scoped))
        })
        .unwrap();
    let runs = Rc::new(Cell::new(0));
    let requests = Rc::new(Cell::new(0));
    let (counted, requested) = (runs.clone(), requests.clone());
    let memo = runtime
        .with_owner(root, |rt| {
            rt.set_request_flush_hook(Some(move |_: &Runtime| requested.set(requested.get() + 1)))?;
            let memo = rt.memo(move |rt| {
                counted.set(counted.get() + 1);
                rt.get(input)
            })?;
            rt.effect(move |rt| rt.get(memo).map(drop))?;
            Ok(memo)
        })
        .unwrap();
    runtime.flush_with(FlushOptions::default()).unwrap();
    for value in [1, 2, 2, 3] {
        seen.push(format!("set {:?}", runtime.set(input, value)));
        seen.push(format!(
            "pending {} requests {} memo {:?} runs {}",
            runtime.has_pending_effects(),
            requests.get(),
            runtime.peek(memo),
            runs.get()
        ));
        runtime.flush_with(FlushOptions::default()).unwrap();
    }
    // Errors, each with its own precedence.
    let other = Runtime::new();
    seen.push(format!("foreign {:?}", other.set(input, 4)));
    seen.push(format!(
        "in callback {:?}",
        runtime.with(input, |_| runtime.set(input, 4))
    ));
    runtime.try_dispose_owner(child).unwrap();
    seen.push(format!("disposed {:?}", runtime.set(scoped, 4)));
    seen.push(format!("value {:?}", runtime.peek(input)));
    runtime.shutdown().unwrap();
    seen.push(format!("closed {:?}", runtime.set(input, 5)));
    seen
}

#[test]
fn primitive_and_general_writes_are_indistinguishable() {
    let primitive = observe(|rt| rt.signal(1).unwrap());
    let general = observe(|rt| rt.signal_with(1, |a, b| a == b).unwrap());
    assert_eq!(primitive, general);
    assert!(primitive.iter().any(|line| line.contains("requests 1")));
    assert!(
        primitive
            .iter()
            .any(|line| line == &format!("foreign {:?}", Err::<(), _>(Error::WrongRuntime)))
    );
}
