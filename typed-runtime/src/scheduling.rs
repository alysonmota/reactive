use super::*;
use std::{rc::Rc, time::Instant};

#[derive(Clone, Copy, Debug)]
pub struct FlushOptions {
    pub max_rounds: usize,
    pub max_work: Option<usize>,
    pub deadline: Option<Instant>,
}
impl Default for FlushOptions {
    fn default() -> Self {
        Self {
            max_rounds: 100,
            max_work: None,
            deadline: None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushOutcome {
    Stabilized,
    Yielded,
    RoundLimit,
    Failed,
}
#[derive(Clone, Debug)]
pub struct FlushReport {
    pub outcome: FlushOutcome,
    pub rounds: usize,
    pub callbacks: usize,
    pub processed_effects: usize,
    pub has_pending_effects: bool,
    pub failure: Option<Rc<Error>>,
}
impl Graph {
    pub(super) fn has_pending_effects(&self) -> bool {
        self.pending_live != 0 || self.current_live != 0
    }
}
pub(super) fn enqueue(g: &mut Graph, key: Key) {
    let Ok(h) = header_mut(g, key) else {
        return;
    };
    if h.kind == Kind::Effect && h.queue == 0 {
        h.queue = 1;
        g.pending.push(key);
        g.pending_live += 1;
        #[cfg(feature = "diagnostics")]
        {
            g.work.tickets_enqueued = g.work.tickets_enqueued.saturating_add(1);
        }
    }
}
pub(super) fn cancel(g: &mut Graph, key: Key) {
    // Teardown may already have marked life false, but no generation has been
    // changed yet. Queue ownership is still valid for this original slot.
    let h = &mut g.hot[key.index as usize];
    let was_pending = h.queue == 1;
    match h.queue {
        1 => g.pending_live -= 1,
        2 => g.current_live -= 1,
        _ => (),
    }
    h.queue = 0;
    if was_pending {
        maintain_pending(g);
    }
}
fn maintain_pending(g: &mut Graph) {
    if g.pending_live == 0 {
        g.pending.clear();
        if g.pending.capacity() > 64 {
            g.pending.shrink_to(64);
        }
    } else if g.pending.len().saturating_sub(g.pending_live) >= 64
        && g.pending.len() / 2 >= g.pending_live
    {
        let mut pending = std::mem::take(&mut g.pending);
        pending.retain(|&k| header(g, k).is_ok_and(|h| h.queue == 1));
        g.pending = pending;
    }
}
struct Batch<'a>(&'a Cell<usize>, usize);
impl Drop for Batch<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}
struct Flush<'a>(&'a Runtime);
impl Drop for Flush<'_> {
    fn drop(&mut self) {
        self.0.0.flushing.set(false);
        // Failure/panic: clear current tickets without dropping user resources.
        // Dirty nodes are not made Clean, and poison prevents another flush.
        self.0.graph(|g| {
            if g.current.is_empty() {
                return;
            }
            let current = std::mem::take(&mut g.current);
            for &key in &current {
                if header(g, key).is_ok_and(|h| h.queue == 2) {
                    cancel(g, key);
                    enqueue(g, key);
                }
            }
            g.current = current;
            g.current.clear();
        });
    }
}
impl Runtime {
    /// Temporarily suspends only the external reader. Nested lazy memos still
    /// install their own tracking contexts; capabilities never become broader.
    pub fn untrack<R>(&self, f: impl FnOnce(&Runtime) -> R) -> R {
        self.boundary(|| Ok(self.untrack_inner(f)))
            .expect("untrack boundary")
    }
    fn untrack_inner<R>(&self, f: impl FnOnce(&Runtime) -> R) -> R {
        let mut f = Protected(self, Some(f));
        struct Restore<'a>(&'a Cell<Option<Key>>, Option<Key>);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _restore = Restore(&self.0.reader, self.0.reader.replace(None));
        let _reader = ReaderRuntime::enter(None);
        self.user(|| f.1.take().unwrap()(self))
    }
    pub fn batch<R>(&self, f: impl FnOnce(&Runtime) -> Result<R>) -> Result<R> {
        self.boundary(|| self.batch_inner(f))
    }
    fn batch_inner<R>(&self, f: impl FnOnce(&Runtime) -> Result<R>) -> Result<R> {
        let mut f = Protected(self, Some(f));
        self.check(READ)?;
        let old = self.0.batch.get();
        let next = old.checked_add(1).ok_or_else(|| self.exhausted())?;
        self.0.batch.set(next);
        let _batch = Batch(&self.0.batch, old);
        self.user(|| f.1.take().unwrap()(self))
    }
    pub fn has_pending_effects(&self) -> bool {
        self.graph(|g| g.has_pending_effects())
    }
    pub fn flush_with(&self, options: FlushOptions) -> Result<FlushReport> {
        self.boundary(|| self.flush_inner(options))
    }
    fn flush_inner(&self, options: FlushOptions) -> Result<FlushReport> {
        self.check(FLUSH)?;
        if self.0.depth.get() != 0
            || self.0.batch.get() != 0
            || self.0.disposal.get() != 0
            || self.0.flushing.get()
        {
            return Err(capability_error(FLUSH));
        }
        self.0.notification_outstanding.set(false);
        self.0.flushing.set(true);
        let _flush = Flush(self);
        let mut report = FlushReport {
            outcome: FlushOutcome::Stabilized,
            rounds: 0,
            callbacks: 0,
            processed_effects: 0,
            has_pending_effects: false,
            failure: None,
        };
        while self.has_pending_effects() {
            if report.rounds >= options.max_rounds {
                report.outcome = FlushOutcome::RoundLimit;
                break;
            }
            if options
                .max_work
                .is_some_and(|n| report.processed_effects >= n)
                || options.deadline.is_some_and(|d| Instant::now() >= d)
            {
                report.outcome = FlushOutcome::Yielded;
                break;
            }
            let opened = self.graph(|g| {
                g.round = g.round.checked_add(1).ok_or(Error::CounterExhausted)?;
                #[cfg(feature = "diagnostics")]
                {
                    g.work.rounds = g.work.rounds.saturating_add(1);
                }
                let mut pending = std::mem::take(&mut g.pending);
                pending.retain(|&key| header(g, key).is_ok_and(|h| h.queue == 1));
                std::mem::swap(&mut pending, &mut g.current);
                g.pending = pending;
                g.current_live = g.pending_live;
                g.pending_live = 0;
                for &key in &g.current {
                    g.hot[key.index as usize].queue = 2;
                }
                // A single ticket is already in order.
                if g.current.len() > 1 {
                    let mut current = std::mem::take(&mut g.current);
                    current.sort_unstable_by_key(|key| {
                        let h = &g.hot[key.index as usize];
                        let c = g.cold[key.index as usize].as_ref().unwrap();
                        (ownership::owner(g, c.owner).unwrap().depth, h.sequence)
                    });
                    g.current = current;
                }
                Ok(g.current.len())
            });
            let count = match opened {
                Ok(n) => n,
                Err(e) => {
                    report.failure = Some(Rc::new(e));
                    break;
                }
            };
            report.rounds += 1;
            #[cfg(feature = "topology-diagnostics")]
            let _topology_round = topology::begin_round(self);
            for i in 0..count {
                let (key, queued) = self.graph(|g| {
                    let key = g.current[i];
                    (key, header(g, key).is_ok_and(|h| h.queue == 2))
                });
                if !queued {
                    continue;
                }
                report.processed_effects += 1;
                #[cfg(feature = "diagnostics")]
                self.count(|w| w.tickets_processed = w.tickets_processed.saturating_add(1));
                // Callback may dispose itself; count executions independently
                // of payload life by the return value of the execution counter.
                let before = self.0.executions.get();
                let result = self.update(key);
                report.callbacks += self.0.executions.get() - before;
                if let Err(e) = result {
                    report.failure = Some(Rc::new(e));
                    break;
                }
                self.graph(|g| {
                    if header(g, key).is_ok() {
                        cancel(g, key);
                        if header(g, key).unwrap().state != State::Clean {
                            enqueue(g, key);
                        }
                    }
                });
            }
            if report.failure.is_some() {
                break;
            }
            self.graph(|g| {
                g.current.clear();
                assert_eq!(g.current_live, 0);
            });
        }
        if let Some(error) = report.failure.as_deref() {
            self.record_failure(*error);
            report.failure = self.first_failure();
            report.outcome = FlushOutcome::Failed;
        }
        drop(_flush);
        report.has_pending_effects = self.has_pending_effects();
        Ok(report)
    }
}
