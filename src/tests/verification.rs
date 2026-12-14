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
        rt.flush(Default::default()).unwrap();
        rt.verify_invariants().unwrap();
    }
    let effect = rt
        .with_owner(root, |rt| {
            rt.effect(|_| Err(RuntimeError::CallbackFailed("test")))
        })
        .unwrap();
    rt.flush(Default::default()).unwrap();
    rt.verify_invariants().unwrap();
    rt.dispose(effect).unwrap();
    rt.verify_invariants().unwrap();
    rt.shutdown().unwrap();
    rt.verify_invariants().unwrap();
}
