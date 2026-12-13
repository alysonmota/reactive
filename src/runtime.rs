//! The public surface of `reactive`, expressed over the typed runtime engine.

use std::{fmt, rc::Rc};

use typed_runtime_prototype as engine;

use crate::{
    DisposeOutcome, EffectHandle, FlushOptions, FlushReport, Memo, OwnerHandle, RuntimeError,
    RuntimeStatus, Signal,
};

/// Explicit shared facade. Owners, not handles, control node lifetimes.
#[derive(Clone)]
#[repr(transparent)]
pub struct Runtime(engine::Runtime);

/// A reference that does not create a runtime → closure → runtime cycle.
#[derive(Clone)]
pub struct WeakRuntime(engine::WeakRuntime);

/// Supported public lifetime boundaries; signal/memo life belongs to owners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposeTarget {
    Owner(OwnerHandle),
    Effect(EffectHandle),
}

impl From<OwnerHandle> for DisposeTarget {
    fn from(owner: OwnerHandle) -> Self {
        Self::Owner(owner)
    }
}

impl From<EffectHandle> for DisposeTarget {
    fn from(effect: EffectHandle) -> Self {
        Self::Effect(effect)
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Debug for WeakRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl WeakRuntime {
    pub fn upgrade(&self) -> Option<Runtime> {
        self.0.upgrade().map(Runtime)
    }
}

impl Runtime {
    /// Convenience constructor. Only identity exhaustion can fail.
    pub fn new() -> Self {
        Self(engine::Runtime::new())
    }

    pub fn try_new() -> Result<Self, RuntimeError> {
        engine::Runtime::try_new().map(Self)
    }

    pub(crate) fn engine(&self) -> &engine::Runtime {
        &self.0
    }

    /// Views the engine reference that a stored callback receives as this type.
    fn from_engine(runtime: &engine::Runtime) -> &Self {
        // SAFETY: `Runtime` is a `repr(transparent)` wrapper of the engine
        // runtime, and the returned reference keeps the input's lifetime.
        unsafe { &*std::ptr::from_ref(runtime).cast::<Self>() }
    }

    pub fn downgrade(&self) -> WeakRuntime {
        WeakRuntime(self.0.downgrade())
    }

    /// Diagnostics remain available after poison or shutdown.
    pub fn status(&self) -> RuntimeStatus {
        self.0.status()
    }

    pub fn first_failure(&self) -> Option<Rc<RuntimeError>> {
        self.0.first_failure()
    }

    /// Secondary teardown failures, in attempt order. No recovery/reset is implied.
    pub fn secondary_failures(&self) -> Vec<Rc<RuntimeError>> {
        self.0.secondary_failures()
    }

    pub fn owner_count(&self) -> usize {
        self.0.owner_count()
    }

    pub fn node_count(&self) -> usize {
        self.0.node_count()
    }

    pub fn create_root(&self) -> Result<OwnerHandle, RuntimeError> {
        self.0.create_root().map(OwnerHandle)
    }

    /// Creates a child of an explicit live owner; owners are never reparented.
    pub fn create_owner(&self, parent: OwnerHandle) -> Result<OwnerHandle, RuntimeError> {
        self.0.create_owner(parent.0).map(OwnerHandle)
    }

    /// Installs a scoped current owner without holding storage borrows.
    /// A returned local error does not poison; a panic does, before propagating.
    pub fn with_owner<R>(
        &self,
        owner: OwnerHandle,
        callback: impl FnOnce(&Runtime) -> Result<R, RuntimeError>,
    ) -> Result<R, RuntimeError> {
        self.0
            .with_owner(owner.0, |runtime| callback(Self::from_engine(runtime)))
    }

    pub fn current_owner(&self) -> Result<Option<OwnerHandle>, RuntimeError> {
        Ok(self.0.current_owner()?.map(OwnerHandle))
    }

    pub fn owner_depth(&self, owner: OwnerHandle) -> Result<usize, RuntimeError> {
        self.0.owner_depth(owner.0)
    }

    /// Destructively detaches the entire target before invoking its cleanups.
    /// No effect is run and no user resource is released under a storage borrow.
    pub fn dispose(
        &self,
        target: impl Into<DisposeTarget>,
    ) -> Result<DisposeOutcome, RuntimeError> {
        match target.into() {
            DisposeTarget::Owner(owner) => self.0.try_dispose_owner(owner.0),
            DisposeTarget::Effect(effect) => self.0.try_dispose(effect.0),
        }
    }

    /// Closes all roots and releases storage resources without running effects.
    /// Idempotent, and available even if the runtime is poisoned.
    pub fn shutdown(&self) -> Result<(), RuntimeError> {
        self.0.shutdown()
    }

    pub fn signal<T: PartialEq + 'static>(&self, initial: T) -> Result<Signal<T>, RuntimeError> {
        self.0.signal(initial).map(Signal)
    }

    /// `signal` with an explicit equality policy.
    pub fn signal_with<T: 'static>(
        &self,
        initial: T,
        comparator: impl Fn(&T, &T) -> bool + 'static,
    ) -> Result<Signal<T>, RuntimeError> {
        self.0.signal_with(initial, comparator).map(Signal)
    }

    /// Creates a lazy derived value owned by the current owner.
    pub fn memo<T: PartialEq + 'static>(
        &self,
        mut compute: impl FnMut(&Runtime) -> Result<T, RuntimeError> + 'static,
    ) -> Result<Memo<T>, RuntimeError> {
        self.0
            .memo(move |runtime| compute(Self::from_engine(runtime)))
            .map(Memo)
    }

    pub fn memo_with<T: 'static>(
        &self,
        mut compute: impl FnMut(&Runtime) -> Result<T, RuntimeError> + 'static,
        comparator: impl Fn(&T, &T) -> bool + 'static,
    ) -> Result<Memo<T>, RuntimeError> {
        self.0
            .memo_with(
                move |runtime| compute(Self::from_engine(runtime)),
                comparator,
            )
            .map(Memo)
    }

    pub fn memo_infallible<T: PartialEq + 'static>(
        &self,
        mut compute: impl FnMut(&Runtime) -> T + 'static,
    ) -> Result<Memo<T>, RuntimeError> {
        self.memo(move |runtime| Ok(compute(runtime)))
    }

    pub fn memo_infallible_with<T: 'static>(
        &self,
        mut compute: impl FnMut(&Runtime) -> T + 'static,
        comparator: impl Fn(&T, &T) -> bool + 'static,
    ) -> Result<Memo<T>, RuntimeError> {
        self.memo_with(move |runtime| Ok(compute(runtime)), comparator)
    }

    /// Schedules an effect owned by the current owner; `flush` runs it.
    pub fn effect(
        &self,
        mut callback: impl FnMut(&Runtime) -> Result<(), RuntimeError> + 'static,
    ) -> Result<EffectHandle, RuntimeError> {
        self.0
            .effect(move |runtime| callback(Self::from_engine(runtime)))
            .map(EffectHandle)
    }

    pub fn effect_infallible(
        &self,
        mut callback: impl FnMut(&Runtime) + 'static,
    ) -> Result<EffectHandle, RuntimeError> {
        self.effect(move |runtime| {
            callback(runtime);
            Ok(())
        })
    }

    /// Registers a one-shot cleanup on the current explicit live owner. Called
    /// in reverse order on disposal or before reexecuting its owning computation.
    pub fn on_cleanup(
        &self,
        mut callback: impl FnMut(&Runtime) -> Result<(), RuntimeError> + 'static,
    ) -> Result<(), RuntimeError> {
        self.0
            .on_cleanup(move |runtime| callback(Self::from_engine(runtime)))
    }

    pub fn on_cleanup_infallible(
        &self,
        mut callback: impl FnMut(&Runtime) + 'static,
    ) -> Result<(), RuntimeError> {
        self.on_cleanup(move |runtime| {
            callback(runtime);
            Ok(())
        })
    }

    /// Temporarily suspends only the external reader. Nested lazy memos still
    /// install their own tracking contexts; capabilities never become broader.
    pub fn untrack<R>(&self, callback: impl FnOnce(&Runtime) -> R) -> R {
        self.0
            .untrack(|runtime| callback(Self::from_engine(runtime)))
    }

    /// Groups host notifications only. Writes/marking remain immediate; reads
    /// remain fresh. Err does not roll back writes or poison by itself.
    pub fn batch<R>(
        &self,
        callback: impl FnOnce(&Runtime) -> Result<R, RuntimeError>,
    ) -> Result<R, RuntimeError> {
        self.0.batch(|runtime| callback(Self::from_engine(runtime)))
    }

    /// Constant-time count of logical live tickets, including the current round.
    /// Diagnostics remain available after poison or shutdown.
    pub fn has_pending_effects(&self) -> bool {
        self.0.has_pending_effects()
    }

    /// Runs pending effects in rounds, within the cooperative budgets.
    pub fn flush(&self, options: FlushOptions) -> Result<FlushReport, RuntimeError> {
        self.0.flush_with(options)
    }

    /// Installs/replaces a scheduler request, not an effect executor. Capturing
    /// handles/WeakRuntime avoids a runtime→hook→runtime retention cycle. The
    /// host must execute its scheduled flush or explicitly rearm after cancelling.
    pub fn set_request_flush_hook(
        &self,
        mut hook: impl FnMut(&Runtime) + 'static,
    ) -> Result<(), RuntimeError> {
        self.0
            .set_request_flush_hook(Some(move |runtime: &engine::Runtime| {
                hook(Self::from_engine(runtime))
            }))
    }

    /// Preserves effect queues for manual flushing.
    pub fn clear_request_flush_hook(&self) -> Result<(), RuntimeError> {
        self.0.clear_request_flush_hook()
    }

    pub fn rearm_flush_notification(&self) -> Result<(), RuntimeError> {
        self.0.rearm_flush_notification()
    }

    pub fn flush_notification_outstanding(&self) -> bool {
        self.0.flush_notification_outstanding()
    }

    /// Explicit audit of the graph invariants.
    #[cfg(any(test, feature = "verification"))]
    pub fn verify_invariants(&self) -> Result<(), RuntimeError> {
        self.0.verify_invariants()
    }
}

#[cfg(feature = "diagnostics")]
impl Runtime {
    pub fn diagnostics(&self) -> Result<crate::RuntimeDiagnostics, RuntimeError> {
        self.0.diagnostics()
    }

    pub fn graph_snapshot(&self) -> Result<crate::GraphSnapshot, RuntimeError> {
        self.0.graph_snapshot()
    }

    pub fn reset_diagnostic_counters(&self) -> Result<(), RuntimeError> {
        self.0.reset_diagnostic_counters()
    }
}
