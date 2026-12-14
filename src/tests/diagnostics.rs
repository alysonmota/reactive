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
    rt.flush(Default::default()).unwrap();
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
    rt.flush(Default::default()).unwrap();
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
