//! P1/P2 research backend, NOT a replacement for the production runtime.
//! Supports typed values, lazy memos, dynamic edges, equality cut and ordered
//! effects, explicit owners/cleanups and cooperative scheduler budgets.
//! Safe entry points retain identity/generation/type/capability
//! checks; unsafe is confined to callback-free graph access and typed cells.
use std::{
    any::TypeId,
    cell::{Cell, UnsafeCell},
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    ptr::NonNull,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod conformance;
#[cfg(feature = "diagnostics")]
mod diagnostics;
mod evaluation;
mod failures;
mod notification;
#[cfg(test)]
mod optimization_tests;
mod ownership;
#[cfg(test)]
mod planning_tests;
#[cfg(test)]
mod production_ports;
#[cfg(test)]
mod production_support;
mod scheduling;
#[cfg(feature = "topology-diagnostics")]
mod topology;
#[cfg(feature = "diagnostics")]
pub use diagnostics::*;
pub use failures::RuntimeStatus;
use failures::capability_error;
pub use ownership::{OwnerHandle, WeakRuntime};
pub use scheduling::{FlushOptions, FlushOutcome, FlushReport};
#[cfg(feature = "topology-diagnostics")]
pub use topology::{
    TopologyPlan, TopologySessionKind, TopologySnapshot, TopologyTrace, TraceRelation,
};

/// Errors are explicit and never replace an invalid access with a default value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidHandle,
    WrongRuntime,
    TypeMismatch,
    Poisoned,
    RuntimeClosed,
    Cycle,
    DepthLimit,
    CounterExhausted,
    MissingOwner,
    InvariantViolation(&'static str),
    UninitializedValue,
    OwnerDisposed,
    UpdateConflict,
    WriteForbidden,
    MutationForbidden,
    Reentrancy,
    CallbackFailed(&'static str),
    Panic,
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposeOutcome {
    Disposed,
    AlreadyDisposed,
}
impl DisposeOutcome {
    fn from_live(live: bool) -> Self {
        if live {
            Self::Disposed
        } else {
            Self::AlreadyDisposed
        }
    }
}

/// Logical queue membership, not evidence that a value is clean or dirty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueueMembership {
    #[default]
    None,
    Pending,
    Current(u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub reads: u64,
    pub memo_executions: u64,
    pub effect_executions: u64,
    pub source_checks: u64,
    pub mark_visits: u64,
    pub state_changes: u64,
    pub tracked_reads: u64,
    pub reconciliations: u64,
    pub edges_added: u64,
    pub edges_removed: u64,
    pub rounds: u64,
    pub tickets_enqueued: u64,
    pub tickets_processed: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    index: u32,
    generation: u32,
}
pub struct Handle<T> {
    runtime: u64,
    key: Key,
    /// Covariant in `T` and `!Send`, like an `Rc` of the value.
    marker: PhantomData<Rc<T>>,
}
impl<T> std::fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handle")
            .field("runtime", &self.runtime)
            .field("key", &self.key)
            .finish()
    }
}
impl<T> Copy for Handle<T> {}
impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> PartialEq for Handle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.runtime == other.runtime && self.key == other.key
    }
}
impl<T> Eq for Handle<T> {}
impl<T> std::hash::Hash for Handle<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self.runtime, self.key.index, self.key.generation).hash(state);
    }
}

const READ: u8 = 1;
const WRITE: u8 = 2;
const CREATE: u8 = 4;
const DISPOSE: u8 = 8;
const FLUSH: u8 = 16;
const ALL: u8 = READ | WRITE | CREATE | DISPOSE | FLUSH;
thread_local! {
    static CAPS: Cell<u8> = const { Cell::new(ALL) };
    static READER_RUNTIME: Cell<Option<u64>> = const { Cell::new(None) };
    static PURE: Cell<bool> = const { Cell::new(false) };
}
struct Caps(u8, bool);
impl Caps {
    fn enter(mask: u8) -> Self {
        Self(CAPS.replace(CAPS.get() & mask), PURE.get())
    }
    fn pure(mask: u8) -> Self {
        let guard = Self::enter(mask);
        PURE.set(true);
        guard
    }
}
impl Drop for Caps {
    fn drop(&mut self) {
        CAPS.set(self.0);
        PURE.set(self.1);
    }
}
struct ReaderRuntime(Option<u64>);
impl ReaderRuntime {
    fn enter(id: Option<u64>) -> Self {
        Self(READER_RUNTIME.replace(id))
    }
}
impl Drop for ReaderRuntime {
    fn drop(&mut self) {
        READER_RUNTIME.set(self.0);
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Clean,
    Check,
    Dirty,
}
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Signal,
    Memo,
    Effect,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvaluationPhase {
    #[default]
    Idle,
    Checking,
    Cleaning,
    Executing,
}
/// Contiguous hot headers. No callback, Vec, TypeId, Rc, or value lives here.
struct Hot {
    revision: u64,
    freshness: u64,
    sequence: u64,
    generation: u32,
    state: State,
    kind: Kind,
    alive: bool,
    phase: EvaluationPhase,
    queue: u8, // 0 none, 1 pending, 2 current
    initialized: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    key: Key,
    revision: u64,
    observer_index: usize,
    freshness: u64,
    live: bool,
}
/// Dependency lists. Committed sources and in-flight reads swap buffers, so both
/// share one representation.
#[cfg(feature = "experimental-inline-reads")]
type Sources = smallvec::SmallVec<[Source; 2]>;
#[cfg(not(feature = "experimental-inline-reads"))]
type Sources = Vec<Source>;
#[derive(Clone, Copy)]
struct Observer {
    key: Key,
    source_index: usize,
}
struct Cold {
    value: NonNull<()>,
    descriptor: Descriptor,
    sources: Sources,
    reads: Sources,
    observers: Vec<Observer>,
    scope_epoch: u64,
    owner: Key,
    execution_owner: Option<Key>,
    failure: Option<Rc<Error>>,
    tracking_prefix: bool,
    scope_deferred: bool,
    scope_position: usize,
}
#[derive(Clone, Copy)]
struct Descriptor {
    type_id: TypeId,
    execute: unsafe fn(NonNull<()>, &Runtime, Key) -> Result<bool>,
    destroy: unsafe fn(NonNull<()>, Option<&Runtime>),
}
type Compute<T> = Box<dyn FnMut(&Runtime) -> Result<T>>;
struct Typed<T> {
    values: UnsafeCell<[Option<T>; 2]>,
    current: Cell<usize>,
    equals: Equality<T>,
}
/// The one allocation of a node: the typed value cell followed by its callback.
/// `repr(C)` keeps the cell at offset zero, so readers, which do not know `C`,
/// cast the node pointer to `Typed<T>`.
#[repr(C)]
struct Node<T, C> {
    cell: Typed<T>,
    compute: UnsafeCell<Option<C>>,
}
/// Largest capture stored inside the node. A callback is moved out of its node
/// while it runs, so bigger ones are boxed to keep that move cheap.
const INLINE_CAPTURE: usize = 64;
type Comparator<T> = Box<dyn Fn(&T, &T) -> bool>;
enum Equality<T> {
    Function(fn(&T, &T) -> bool),
    Captured(Comparator<T>),
    /// `PartialEq::eq` of a std primitive. Runs no user code, cannot panic and
    /// cannot touch any runtime, so callers may skip the user-code protections.
    Primitive(fn(&T, &T) -> bool),
}
impl<T> Equality<T> {
    fn equal(&self, a: &T, b: &T) -> bool {
        match self {
            Self::Function(f) | Self::Primitive(f) => f(a, b),
            Self::Captured(f) => f(a, b),
        }
    }
    fn is_trusted(&self) -> bool {
        matches!(self, Self::Primitive(_))
    }
}
impl<T: PartialEq + 'static> Equality<T> {
    /// Default equality: trusted only for std primitives, whose `eq` is not user code.
    fn partial_eq() -> Self {
        macro_rules! primitive {
            ($($t:ty),*) => {
                let id = TypeId::of::<T>();
                if false $(|| id == TypeId::of::<$t>())* {
                    return Self::Primitive(T::eq);
                }
            };
        }
        primitive!(
            bool,
            char,
            u8,
            u16,
            u32,
            u64,
            u128,
            usize,
            i8,
            i16,
            i32,
            i64,
            i128,
            isize,
            f32,
            f64,
            ()
        );
        Self::Function(T::eq)
    }
}
impl<T, C> Node<T, C> {
    fn new(value: Option<T>, compute: Option<C>, equals: Equality<T>) -> Self {
        Self {
            cell: Typed {
                values: UnsafeCell::new([value, None]),
                current: Cell::new(0),
                equals,
            },
            compute: UnsafeCell::new(compute),
        }
    }
}
/// Edge lists of disposed nodes, handed to new ones, so that replacing nodes
/// does not allocate their lists again.
#[derive(Default)]
struct Spare {
    sources: Vec<Sources>,
    observers: Vec<Vec<Observer>>,
    /// Emptied buffers that carried retired nodes out of the graph.
    retired: Vec<Vec<Cold>>,
    /// Work lists of the last disposal, kept so the next one allocates none.
    detach: ownership::DetachScratch,
    /// Emptied child and node lists of disposed owners, for the next owners.
    owner_children: Vec<Vec<ownership::Child>>,
    owner_nodes: Vec<Vec<Key>>,
}
/// Retired-node buffers kept, and the largest kept (in nodes).
const SPARE_BUFFERS: usize = 4;
const SPARE_BUFFER_NODES: usize = 4096;
/// Lists kept of each kind, and the only size kept: the one a first push makes.
const SPARE_LISTS: usize = 1024;
const SPARE_CAPACITY: usize = 4;
/// Owner lists kept of each kind, and the largest kept (in entries).
const SPARE_OWNER_LISTS: usize = 64;
const SPARE_OWNER_LIST_LEN: usize = 16;
impl Spare {
    /// Takes the lists of a node that is going away. Nothing is freed here: the
    /// graph is borrowed and the allocator may reenter the runtime.
    fn recycle(&mut self, node: &mut Cold) {
        // Inline sources never allocate a first list, so none would be reused.
        if cfg!(not(feature = "experimental-inline-reads")) {
            for list in [&mut node.sources, &mut node.reads] {
                if list.capacity() == SPARE_CAPACITY && self.sources.len() < SPARE_LISTS {
                    list.clear();
                    self.sources.push(std::mem::take(list));
                }
            }
        }
        let list = &mut node.observers;
        if list.capacity() == SPARE_CAPACITY && self.observers.len() < SPARE_LISTS {
            list.clear();
            self.observers.push(std::mem::take(list));
        }
    }
    /// A buffer for `len` retired nodes, reusing one still warm in cache
    /// instead of taking fresh memory for every disposal.
    fn retired_buffer(&mut self, len: usize) -> Vec<Cold> {
        match self.retired.pop() {
            Some(mut buffer) => {
                buffer.reserve(len);
                buffer
            }
            None => Vec::with_capacity(len),
        }
    }
    /// Keeps an emptied buffer, or hands it back to be freed once the graph is
    /// no longer borrowed.
    fn keep_retired_buffer(&mut self, buffer: Vec<Cold>) -> Option<Vec<Cold>> {
        debug_assert!(buffer.is_empty());
        if buffer.capacity() == 0 {
            None
        } else if buffer.capacity() <= SPARE_BUFFER_NODES && self.retired.len() < SPARE_BUFFERS {
            self.retired.push(buffer);
            None
        } else {
            Some(buffer)
        }
    }
    /// The read list for a new node of `kind`. Signals read nothing.
    fn sources(&mut self, kind: Kind) -> Sources {
        match kind {
            Kind::Signal => Sources::new(),
            _ => self.sources.pop().unwrap_or_default(),
        }
    }
    /// The observer list for a new node of `kind`. Effects are never observed.
    fn observers(&mut self, kind: Kind) -> Vec<Observer> {
        match kind {
            Kind::Effect => Vec::new(),
            _ => self.observers.pop().unwrap_or_default(),
        }
    }
}
struct Graph {
    #[cfg(test)]
    node_limit: usize,
    #[cfg(feature = "diagnostics")]
    work: Work,
    hot: Vec<Hot>,
    cold: Vec<Option<Cold>>,
    free: Vec<u32>,
    marks: Vec<(Key, State)>,
    pending: Vec<Key>,
    current: Vec<Key>,
    pending_live: usize,
    current_live: usize,
    round: u64,
    owners: Vec<ownership::OwnerSlot>,
    owner_free: Vec<u32>,
    roots: Vec<Key>,
    exhausted: bool,
    sequence: u64,
    spare: Spare,
}
struct Inner {
    kernel_active: Cell<bool>,
    id: u64,
    graph: UnsafeCell<Graph>,
    reader: Cell<Option<Key>>,
    depth: Cell<usize>,
    status: Cell<u8>, // 0 healthy, 1 poisoned, 2 closed
    flushing: Cell<bool>,
    owner: Cell<Option<Key>>,
    pending_owner: Cell<Option<ownership::PendingOwner>>,
    frames: std::cell::RefCell<Vec<evaluation::Frame>>,
    #[cfg(feature = "topology-diagnostics")]
    topology_enabled: Cell<bool>,
    #[cfg(feature = "topology-diagnostics")]
    topology: std::cell::RefCell<topology::Storage>,
    batch: Cell<usize>,
    disposal: Cell<usize>,
    executions: Cell<usize>,
    notification_depth: Cell<usize>,
    notification_outstanding: Cell<bool>,
    /// Mirrors `hook.is_some()` so that `notify` costs one load without a hook.
    hook_installed: Cell<bool>,
    hook: std::cell::RefCell<Option<notification::Hook>>,
    failures: std::cell::RefCell<failures::Failures>,
    #[cfg(feature = "diagnostics")]
    diagnostic: std::cell::RefCell<diagnostics::DiagnosticStorage>,
}
#[derive(Clone)]
pub struct Runtime(Rc<Inner>);
static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);
fn allocate_identity(counter: &AtomicU64) -> Result<u64> {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| Error::CounterExhausted)
}

fn header(g: &Graph, key: Key) -> Result<&Hot> {
    let h = g.hot.get(key.index as usize).ok_or(Error::InvalidHandle)?;
    if h.alive && h.generation == key.generation {
        Ok(h)
    } else {
        Err(Error::InvalidHandle)
    }
}
fn header_mut(g: &mut Graph, key: Key) -> Result<&mut Hot> {
    let h = g
        .hot
        .get_mut(key.index as usize)
        .ok_or(Error::InvalidHandle)?;
    if h.alive && h.generation == key.generation {
        Ok(h)
    } else {
        Err(Error::InvalidHandle)
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("identity", &self.0.id)
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}
impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}
impl Runtime {
    pub fn new() -> Self {
        Self::try_new().expect("runtime identity exhausted")
    }
    pub fn try_new() -> Result<Self> {
        let id = allocate_identity(&NEXT_RUNTIME)?;
        Ok(Self(Rc::new(Inner {
            kernel_active: Cell::new(false),
            id,
            graph: UnsafeCell::new(Graph {
                #[cfg(test)]
                node_limit: u32::MAX as usize,
                #[cfg(feature = "diagnostics")]
                work: Work::default(),
                hot: Vec::with_capacity(RESERVE_NODES),
                cold: Vec::with_capacity(RESERVE_NODES),
                free: Vec::new(),
                marks: Vec::new(),
                pending: Vec::new(),
                current: Vec::new(),
                spare: Spare::default(),
                pending_live: 0,
                current_live: 0,
                round: 0,
                owners: Vec::new(),
                owner_free: Vec::new(),
                roots: Vec::new(),
                exhausted: false,
                sequence: 0,
            }),
            reader: Cell::new(None),
            depth: Cell::new(0),
            status: Cell::new(0),
            flushing: Cell::new(false),
            owner: Cell::new(None),
            pending_owner: Cell::new(None),
            frames: Default::default(),
            #[cfg(feature = "topology-diagnostics")]
            topology_enabled: Cell::new(false),
            #[cfg(feature = "topology-diagnostics")]
            topology: Default::default(),
            batch: Cell::new(0),
            disposal: Cell::new(0),
            executions: Cell::new(0),
            notification_depth: Cell::new(0),
            notification_outstanding: Cell::new(false),
            hook_installed: Cell::new(false),
            hook: std::cell::RefCell::new(None),
            failures: Default::default(),
            #[cfg(feature = "diagnostics")]
            diagnostic: Default::default(),
        })))
    }
    /// PRIVATE callback-free kernel. Every callsite must contain no user code,
    /// including Drop, Clone, equality or arbitrary descriptor operations. R
    /// cannot borrow g. No &mut Graph crosses recursion/callbacks. Vec growth
    /// is allowed here; header references are never cached outside the kernel.
    fn graph<R>(&self, f: impl FnOnce(&mut Graph) -> R) -> R {
        let _kernel = {
            assert!(
                !self.0.kernel_active.replace(true),
                "recursive graph kernel"
            );
            struct Kernel<'a>(&'a Cell<bool>);
            impl Drop for Kernel<'_> {
                fn drop(&mut self) {
                    self.0.set(false);
                }
            }
            Kernel(&self.0.kernel_active)
        };
        // SAFETY: single-threaded Rc runtime; audited private kernels do not
        // reenter this function, and never return references into the graph.
        let g = unsafe { &mut *self.0.graph.get() };
        let result = f(g);
        if g.exhausted && self.0.status.get() == 0 {
            self.record_failure(Error::CounterExhausted);
        }
        result
    }
    /// [`Self::graph`] for the clean read: the same guard, without the
    /// epilogue that reports counter exhaustion. Only `mark` exhausts a
    /// counter, and reads never reach it.
    fn graph_reading<R>(&self, f: impl FnOnce(&mut Graph) -> R) -> R {
        let _kernel = {
            assert!(
                !self.0.kernel_active.replace(true),
                "recursive graph kernel"
            );
            struct Kernel<'a>(&'a Cell<bool>);
            impl Drop for Kernel<'_> {
                fn drop(&mut self) {
                    self.0.set(false);
                }
            }
            Kernel(&self.0.kernel_active)
        };
        // SAFETY: as in `graph`.
        f(unsafe { &mut *self.0.graph.get() })
    }
    #[cfg(feature = "diagnostics")]
    fn count(&self, f: impl FnOnce(&mut Work)) {
        self.graph(|g| f(&mut g.work));
    }
    pub fn work(&self) -> Option<Work> {
        #[cfg(feature = "diagnostics")]
        {
            Some(self.graph(|g| g.work))
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            None
        }
    }
    pub fn reset_work(&self) {
        #[cfg(feature = "diagnostics")]
        self.graph(|g| g.work = Work::default());
    }
    fn check(&self, operation: u8) -> Result<()> {
        match self.0.status.get() {
            1 => return Err(Error::Poisoned),
            2 => return Err(Error::RuntimeClosed),
            _ => (),
        }
        if CAPS.get() & operation != operation {
            return Err(capability_error(operation));
        }
        Ok(())
    }
    fn user<T>(&self, f: impl FnOnce() -> T) -> T {
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(value) => value,
            Err(panic) => {
                self.record_failure(Error::Panic);
                resume_unwind(panic)
            }
        }
    }
    fn retire<T>(&self, value: T) {
        if !std::mem::needs_drop::<T>() {
            drop(value);
            return;
        }
        let _caps = Caps::enter(0);
        let _reader = ReaderRuntime::enter(None);
        let before = self.failure_count();
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
            if self.failure_count() == before {
                self.record_teardown_failure(Error::Panic);
            }
            resume_unwind(panic);
        }
    }
    fn insert<T: 'static, C: FnMut(&Runtime) -> Result<T> + 'static>(
        &self,
        value: Option<T>,
        compute: Option<C>,
        kind: Kind,
        equals: Equality<T>,
    ) -> Result<Handle<T>> {
        self.boundary(|| self.insert_inner(value, compute, kind, equals))
    }
    fn insert_inner<T: 'static, C: FnMut(&Runtime) -> Result<T> + 'static>(
        &self,
        value: Option<T>,
        compute: Option<C>,
        kind: Kind,
        equals: Equality<T>,
    ) -> Result<Handle<T>> {
        let mut value = Protected(self, Some(value));
        let mut compute = Protected(self, Some(compute));
        let mut equals = Protected(self, Some(equals));
        self.check(CREATE)?;
        let owner = self.current_owner_key()?.ok_or(Error::MissingOwner)?;
        self.graph(|g| {
            ownership::owner(g, owner)
                .map(|_| ())
                .map_err(|_| Error::OwnerDisposed)
        })?;
        let initialized = value.1.as_ref().unwrap().is_some();
        let inserted = self.graph(|g| {
            let sequence = g.sequence.checked_add(1).ok_or_else(|| self.exhausted())?;
            #[cfg(test)]
            let limit = g.node_limit;
            #[cfg(not(test))]
            let limit = u32::MAX as usize;
            if g.free.is_empty() && g.hot.len() >= limit {
                return Err(Error::CounterExhausted);
            }
            let index = if let Some(index) = g.free.pop() {
                index
            } else {
                let index = g.hot.len() as u32;
                g.hot.push(Hot {
                    revision: 0,
                    freshness: 0,
                    sequence,
                    generation: 1,
                    state: State::Clean,
                    kind,
                    alive: false,
                    phase: EvaluationPhase::Idle,
                    queue: 0,
                    initialized,
                });
                g.cold.push(None);
                index
            };
            g.sequence = sequence;
            let h = &mut g.hot[index as usize];
            *h = Hot {
                revision: 0,
                freshness: 0,
                sequence,
                generation: h.generation,
                state: if initialized {
                    State::Clean
                } else {
                    State::Dirty
                },
                kind,
                alive: true,
                phase: EvaluationPhase::Idle,
                queue: u8::from(kind == Kind::Effect),
                initialized,
            };
            let key = Key {
                index,
                generation: h.generation,
            };
            if kind == Kind::Effect {
                g.pending.push(key);
                g.pending_live += 1;
                #[cfg(feature = "diagnostics")]
                {
                    g.work.tickets_enqueued = g.work.tickets_enqueued.saturating_add(1);
                }
            }
            ownership::owner_mut(g, owner)?.nodes.push(key);
            Ok(key)
        });
        let key = inserted?;
        // Preflight complete; allocate outside graph access. Inputs remain
        // independently protected on failure before this point.
        let cell = Box::new(Node::new(
            value.1.take().unwrap(),
            compute.1.take().unwrap(),
            equals.1.take().unwrap(),
        ));
        let ptr = NonNull::from(Box::leak(cell)).cast();
        self.graph(|g| {
            g.cold[key.index as usize] = Some(Cold {
                value: ptr,
                descriptor: Descriptor {
                    type_id: TypeId::of::<T>(),
                    execute: execute::<T, C>,
                    destroy: destroy::<T, C>,
                },
                sources: Sources::new(),
                reads: g.spare.sources(kind),
                observers: g.spare.observers(kind),
                scope_epoch: 0,
                owner,
                execution_owner: None,
                failure: None,
                tracking_prefix: true,
                scope_deferred: false,
                scope_position: usize::MAX,
            })
        });
        Ok(Handle {
            runtime: self.0.id,
            key,
            marker: PhantomData,
        })
    }
    pub fn signal<T: PartialEq + 'static>(&self, value: T) -> Result<Handle<T>> {
        self.insert(
            Some(value),
            None::<Compute<T>>,
            Kind::Signal,
            Equality::partial_eq(),
        )
    }
    pub fn signal_with<T: 'static>(
        &self,
        value: T,
        equals: impl Fn(&T, &T) -> bool + 'static,
    ) -> Result<Handle<T>> {
        self.insert(
            Some(value),
            None::<Compute<T>>,
            Kind::Signal,
            Equality::Captured(Box::new(equals)),
        )
    }
    pub fn memo<T: PartialEq + 'static>(
        &self,
        compute: impl FnMut(&Runtime) -> Result<T> + 'static,
    ) -> Result<Handle<T>> {
        self.computed(compute, Kind::Memo, Equality::partial_eq())
    }
    pub fn memo_with<T: 'static>(
        &self,
        compute: impl FnMut(&Runtime) -> Result<T> + 'static,
        equals: impl Fn(&T, &T) -> bool + 'static,
    ) -> Result<Handle<T>> {
        self.computed(compute, Kind::Memo, Equality::Captured(Box::new(equals)))
    }
    pub fn effect(
        &self,
        callback: impl FnMut(&Runtime) -> Result<()> + 'static,
    ) -> Result<Handle<()>> {
        self.computed(callback, Kind::Effect, Equality::partial_eq())
    }
    fn computed<T: 'static, C: FnMut(&Runtime) -> Result<T> + 'static>(
        &self,
        compute: C,
        kind: Kind,
        equals: Equality<T>,
    ) -> Result<Handle<T>> {
        if size_of::<C>() > INLINE_CAPTURE {
            let boxed: Compute<T> = Box::new(compute);
            self.insert(None, Some(boxed), kind, equals)
        } else {
            self.insert(None, Some(compute), kind, equals)
        }
    }
    fn resolve<T: 'static>(&self, handle: Handle<T>) -> Result<NonNull<Typed<T>>> {
        if handle.runtime != self.0.id {
            return Err(Error::WrongRuntime);
        }
        self.graph(|g| {
            header(g, handle.key)?;
            let c = g.cold[handle.key.index as usize]
                .as_ref()
                .ok_or(Error::InvalidHandle)?;
            if c.descriptor.type_id != TypeId::of::<T>() {
                return Err(Error::TypeMismatch);
            }
            Ok(c.value.cast())
        })
    }
    /// Checks runtime, generation, life, node kind and stored value type.
    /// Does not read a value, evaluate a computation or create an edge.
    pub fn validate<T: 'static>(&self, handle: Handle<T>, kind: Kind) -> Result<()> {
        self.check(READ)?;
        self.resolve(handle)?;
        if self.graph(|g| header(g, handle.key).is_ok_and(|h| h.kind == kind)) {
            Ok(())
        } else {
            Err(Error::TypeMismatch)
        }
    }
    pub fn get<T: Copy + 'static>(&self, handle: Handle<T>) -> Result<T> {
        self.read_copy(handle, true)
    }
    pub fn get_cloned<T: Clone + 'static>(&self, handle: Handle<T>) -> Result<T> {
        self.read::<T, T, true>(handle, true, Clone::clone)
    }
    pub fn with<T: 'static, R>(&self, handle: Handle<T>, f: impl FnOnce(&T) -> R) -> Result<R> {
        self.read::<T, R, true>(handle, true, f)
    }
    pub fn peek<T: Copy + 'static>(&self, handle: Handle<T>) -> Result<T> {
        self.read_copy(handle, false)
    }
    fn read_copy<T: Copy + 'static>(&self, handle: Handle<T>, track: bool) -> Result<T> {
        if let Err(error) = self.check(READ) {
            return self.read_copy_failed(error);
        }
        let fast = self.graph_reading(|g| {
            if handle.runtime != self.0.id {
                return Err(Error::WrongRuntime);
            }
            let h = header(g, handle.key)?;
            let c = g.cold[handle.key.index as usize]
                .as_ref()
                .ok_or(Error::InvalidHandle)?;
            if h.kind == Kind::Effect {
                return Err(Error::TypeMismatch);
            }
            // A `Handle<T>` is only built by `insert::<T>`, which stores the same
            // `T`, and the runtime id and generation matched above, so the type
            // cannot differ. Checked in debug builds (and Miri) only.
            debug_assert_eq!(c.descriptor.type_id, TypeId::of::<T>());
            if track && READER_RUNTIME.get().is_some_and(|id| id != self.0.id) {
                return Err(Error::WrongRuntime);
            }
            if h.phase != EvaluationPhase::Idle || h.state != State::Clean || !h.initialized {
                return Ok(None);
            }
            let (revision, freshness) = (h.revision, h.freshness);
            let ptr = c.value.cast::<Typed<T>>();
            // SAFETY: type, generation, life, kind and initialization were
            // checked in this kernel. T: Copy runs no user code. No reference
            // escapes, and tracking Vec growth happens only AFTER the copy.
            let value = unsafe {
                let cell = ptr.as_ref();
                (&*cell.values.get())[cell.current.get()]
                    .as_ref()
                    .copied()
                    .ok_or(Error::UninitializedValue)?
            };
            if track && let Some(reader) = self.0.reader.get() {
                record_resolved_read(g, reader, handle.key, revision, freshness)?;
            }
            #[cfg(feature = "diagnostics")]
            {
                g.work.reads = g.work.reads.saturating_add(1);
            }
            // A request can only be owed while an effect waits, and the graph
            // is already open here. Read last: the growth above may allocate.
            Ok(Some((value, g.has_pending_effects())))
        });
        match fast {
            Ok(Some((value, pending))) => {
                if pending {
                    self.notify();
                }
                Ok(value)
            }
            Ok(None) => self.read_slow(handle, track),
            Err(error) => self.read_copy_failed(error),
        }
    }
    #[cold]
    #[inline(never)]
    fn read_slow<T: Copy + 'static>(&self, handle: Handle<T>, track: bool) -> Result<T> {
        self.read::<T, T, false>(handle, track, |v| *v)
    }
    /// Failure tail of [`Self::read_copy`], kept out of line so the clean
    /// read stays small.
    #[cold]
    #[inline(never)]
    fn read_copy_failed<T>(&self, error: Error) -> Result<T> {
        #[cfg(feature = "diagnostics")]
        self.count(|w| w.reads = w.reads.saturating_add(1));
        self.notify();
        Err(error)
    }
    fn read<T: 'static, R, const CALLBACK: bool>(
        &self,
        handle: Handle<T>,
        track: bool,
        f: impl FnOnce(&T) -> R,
    ) -> Result<R> {
        self.boundary(|| self.read_inner::<T, R, CALLBACK>(handle, track, f))
    }
    fn read_inner<T: 'static, R, const CALLBACK: bool>(
        &self,
        handle: Handle<T>,
        track: bool,
        f: impl FnOnce(&T) -> R,
    ) -> Result<R> {
        let mut f = Protected(self, Some(f));
        #[cfg(feature = "diagnostics")]
        self.count(|w| w.reads = w.reads.saturating_add(1));
        self.check(READ)?;
        self.resolve(handle)?;
        if self.graph(|g| header(g, handle.key).is_ok_and(|h| h.kind == Kind::Effect)) {
            return Err(Error::TypeMismatch);
        }
        if track && READER_RUNTIME.get().is_some_and(|id| id != self.0.id) {
            return Err(Error::WrongRuntime);
        }
        self.update(handle.key)?;
        // Resolve again after user code; no pointer acquired before update is reused.
        let ptr = self.resolve(handle)?;
        if track && let Some(reader) = self.0.reader.get() {
            self.graph(|g| record_read(g, reader, handle.key))?;
        }
        // SAFETY: resolve proved descriptor and life. The pinned Typed<T>
        // allocation cannot be disposed/mutated during this protected callback;
        // all safe runtime entry points enforce cumulative TLS capabilities.
        let mut read = || unsafe {
            let cell = ptr.as_ref();
            let values = &*cell.values.get();
            f.1.take().unwrap()(
                values[cell.current.get()]
                    .as_ref()
                    .expect("initialized typed value"),
            )
        };
        if CALLBACK {
            let _caps = Caps::enter(0);
            let _reader = ReaderRuntime::enter(None);
            Ok(self.user(read))
        } else {
            // Private callers are exclusively get/peek with T: Copy and a
            // plain dereference closure. There is no user code to restrict.
            Ok(read())
        }
    }
    pub fn set<T: 'static>(&self, handle: Handle<T>, value: T) -> Result<()> {
        let mut value = Some(value);
        // The boundary's overflow contract belongs to the general path.
        if self.0.notification_depth.get() != usize::MAX
            && let Some(result) = self.set_primitive(handle, &mut value)
        {
            return result;
        }
        let value = value.expect("the primitive path keeps the value when it declines");
        self.boundary(|| self.set_inner(handle, value))
    }
    /// Writes a signal whose equality is a std primitive's, in ONE graph kernel:
    /// comparison, publication and marking have no user code between them.
    ///
    /// Returns `None`, with `value` untouched, for everything else, including
    /// every error, which the general path reports.
    fn set_primitive<T: 'static>(
        &self,
        handle: Handle<T>,
        value: &mut Option<T>,
    ) -> Option<Result<()>> {
        if handle.runtime != self.0.id || self.check(WRITE).is_err() {
            return None;
        }
        // The replaced value on a change, the rejected one on an equal write.
        let retired = self.graph(|g| {
            let h = header(g, handle.key).ok()?;
            if h.kind != Kind::Signal {
                return None;
            }
            let revision = h.revision.checked_add(1)?;
            let freshness = h.freshness.checked_add(1)?;
            let c = g.cold[handle.key.index as usize].as_ref()?;
            if c.descriptor.type_id != TypeId::of::<T>() {
                return None;
            }
            // SAFETY: type, generation and life were checked in this kernel.
            // The equality is trusted, so no user code runs while the value is
            // borrowed, and no reference escapes the kernel.
            let replaced = unsafe {
                let cell = c.value.cast::<Typed<T>>();
                let cell = cell.as_ref();
                if !cell.equals.is_trusted() {
                    return None;
                }
                let slot = &mut (&mut *cell.values.get())[cell.current.get()];
                if cell.equals.equal(slot.as_ref()?, value.as_ref()?) {
                    return value.take();
                }
                std::mem::replace(slot, value.take())
            };
            let h = header_mut(g, handle.key).ok()?;
            h.revision = revision;
            h.freshness = freshness;
            #[cfg(feature = "topology-diagnostics")]
            if self.0.topology_enabled.get() {
                self.0.topology.borrow_mut().changed(handle.key);
            }
            mark(g, handle.key);
            replaced
        });
        // Declined: the value is still here.
        if value.is_some() {
            return None;
        }
        self.retire(retired);
        if self.0.status.get() == 1 {
            return Some(Err(self
                .first_failure()
                .as_deref()
                .copied()
                .unwrap_or(Error::Poisoned)));
        }
        self.notify();
        Some(Ok(()))
    }
    fn set_inner<T: 'static>(&self, handle: Handle<T>, value: T) -> Result<()> {
        let mut value = Protected(self, Some(value));
        self.check(WRITE)?;
        let ptr = self.resolve(handle)?;
        let signal = self.graph(|g| header(g, handle.key).map(|h| h.kind == Kind::Signal))?;
        if !signal {
            return Err(Error::TypeMismatch);
        }
        let equal = {
            let _caps = Caps::pure(0);
            let _reader = ReaderRuntime::enter(None);
            // SAFETY: resolved type and pinned allocation; equality forbids
            // all reactive reentry, so neither operand may be invalidated.
            self.user(|| unsafe {
                let cell = ptr.as_ref();
                cell.equals.equal(
                    (&*cell.values.get())[cell.current.get()].as_ref().unwrap(),
                    value.1.as_ref().unwrap(),
                )
            })
        };
        self.check(WRITE)?;
        if equal {
            return Ok(());
        }
        let revision = self.graph(|g| {
            let h = header(g, handle.key)?;
            Ok((
                h.revision.checked_add(1).ok_or(Error::CounterExhausted)?,
                h.freshness.checked_add(1).ok_or(Error::CounterExhausted)?,
            ))
        });
        let revision = match revision {
            Ok(n) => n,
            Err(e) => {
                self.record_failure(e);
                return Err(e);
            }
        };
        // SAFETY: no user code since resolution; no value reference survives
        // the comparator scope; the old T is extracted before protected Drop.
        let old = unsafe {
            let cell = ptr.as_ref();
            (&mut *cell.values.get())[cell.current.get()].replace(value.1.take().unwrap())
        };
        let visits = self.graph(|g| {
            let h = header_mut(g, handle.key).unwrap();
            h.revision = revision.0;
            h.freshness = revision.1;
            #[cfg(feature = "topology-diagnostics")]
            if self.0.topology_enabled.get() {
                self.0.topology.borrow_mut().changed(handle.key);
            }
            mark(g, handle.key)
        });
        let _ = visits;
        self.retire(old);
        if self.0.status.get() == 1 {
            return Err(self
                .first_failure()
                .as_deref()
                .copied()
                .unwrap_or(Error::Poisoned));
        }
        Ok(())
    }
    fn update(&self, key: Key) -> Result<()> {
        #[cfg(feature = "topology-diagnostics")]
        let _topology = topology::begin_read(self, key);
        evaluation::update(self, key)
    }
    /// Reconciles only a still-live node, in ONE graph kernel: the liveness check
    /// and the reconciliation have no user code between them.
    fn reconcile_live(&self, key: Key) -> Result<()> {
        self.reconcile_with(key, true).map(|_| ())
    }
    fn reconcile_with(&self, key: Key, skip_dead: bool) -> Result<bool> {
        let result = self.graph(|g| {
            if skip_dead && header(g, key).is_err() {
                return Ok(false);
            }
            #[cfg(feature = "diagnostics")]
            {
                g.work.reconciliations = g.work.reconciliations.saturating_add(1);
            }
            header(g, key)?;
            // Stable reads need no buffer swap, retain, unlink or rebuilding.
            // Update matched revisions while checking the stable prefix. If a
            // later pair diverges, fallback replaces sources with reads; unlink
            // uses only keys/backlink ordinals, never these revision fields.
            // No callback or fallible operation observes the partial update.
            let c = g.cold[key.index as usize].as_mut().unwrap();
            let mut state = State::Clean;
            let stable = c.tracking_prefix
                && c.sources.len() == c.reads.len()
                && c.sources.iter_mut().zip(&c.reads).all(|(a, b)| {
                    if !a.live || a.key != b.key {
                        return false;
                    }
                    let Some(h) = g.hot.get(b.key.index as usize) else {
                        return false;
                    };
                    if !h.alive || h.generation != b.key.generation {
                        return false;
                    }
                    if h.revision != b.revision {
                        state = State::Dirty;
                    } else if h.freshness != b.freshness || h.state != State::Clean {
                        state = state.max(State::Check);
                    }
                    a.revision = b.revision;
                    a.freshness = b.freshness;
                    true
                });
            if stable {
                c.reads.clear();
                // `key` was resolved at the top of this same kernel and nothing
                // in the stable path can retire it.
                let h = &mut g.hot[key.index as usize];
                h.state = state;
                h.initialized = true;
                return Ok(true);
            }
            // Move reusable buffers out, do not allocate or drop user payloads.
            let c = g.cold[key.index as usize].as_mut().unwrap();
            let mut old = std::mem::take(&mut c.sources);
            let mut new = std::mem::take(&mut c.reads);
            let mut state = State::Clean;
            new.retain(|source| {
                let Ok(h) = header(g, source.key) else {
                    state = State::Dirty;
                    return false;
                };
                if h.revision != source.revision {
                    state = State::Dirty;
                } else if h.freshness != source.freshness || h.state != State::Clean {
                    state = state.max(State::Check);
                }
                true
            });
            if old.len() != new.len()
                || old.iter().zip(&new).any(|(a, b)| !a.live || a.key != b.key)
            {
                for source in &old {
                    unlink(g, *source, key);
                }
                for (source_index, source) in new.iter_mut().enumerate() {
                    header(g, source.key)?;
                    let observers = &mut g.cold[source.key.index as usize]
                        .as_mut()
                        .unwrap()
                        .observers;
                    source.observer_index = observers.len();
                    observers.push(Observer { key, source_index });
                    #[cfg(feature = "diagnostics")]
                    {
                        g.work.edges_added = g.work.edges_added.saturating_add(1);
                    }
                }
            } else {
                for (old, new) in old.iter().zip(&mut new) {
                    new.observer_index = old.observer_index;
                }
            }
            old.clear();
            let c = g.cold[key.index as usize].as_mut().unwrap();
            c.sources = new;
            c.reads = old;
            let h = header_mut(g, key)?;
            h.state = state;
            h.initialized = true;
            Ok(true)
        });
        #[cfg(feature = "topology-diagnostics")]
        if matches!(result, Ok(true)) && self.0.topology_enabled.get() {
            topology::completed(self, key);
        }
        result
    }
    pub fn flush(&self) -> Result<usize> {
        let report = self.flush_with(Default::default())?;
        if let Some(error) = report.failure.as_deref() {
            return Err(*error);
        }
        if report.outcome != FlushOutcome::Stabilized {
            return Err(Error::DepthLimit);
        }
        Ok(report.callbacks)
    }
    pub fn dispose<T: 'static>(&self, handle: Handle<T>) -> Result<()> {
        self.boundary(|| {
            if CAPS.get() & DISPOSE == 0 {
                return Err(capability_error(DISPOSE));
            }
            if handle.runtime != self.0.id {
                return Err(Error::WrongRuntime);
            }
            self.next_disposal_depth()?;
            if self.graph(|g| header(g, handle.key).is_err()) {
                return Ok(());
            }
            self.resolve(handle)?;
            self.dispose_node(handle.key)
        })
    }
    /// `dispose` that also reports whether the node was still alive.
    pub fn try_dispose<T: 'static>(&self, handle: Handle<T>) -> Result<DisposeOutcome> {
        let live = handle.runtime == self.0.id && self.graph(|g| header(g, handle.key).is_ok());
        self.dispose(handle)
            .map(|()| DisposeOutcome::from_live(live))
    }
    pub fn shutdown(&self) -> Result<()> {
        if CAPS.get() & DISPOSE == 0 {
            return Err(capability_error(DISPOSE));
        }
        self.boundary(|| {
            self.next_disposal_depth()?;
            if self.0.status.get() == 0 {
                self.0.status.set(2);
            }
            self.0.notification_outstanding.set(false);
            self.0.hook_installed.set(false);
            let hook = self.0.hook.take();
            let mut hook = Protected(self, Some(hook));
            let result = self.shutdown_owners();
            self.retire(hook.1.take());
            result
        })
    }
    pub fn layout() -> (usize, usize) {
        (std::mem::size_of::<Hot>(), std::mem::size_of::<Cold>())
    }
    pub fn is_poisoned(&self) -> bool {
        self.0.status.get() == 1
    }
    /// Explicit audit; never called by normal reads/writes or timing adapters.
    pub fn verify_invariants(&self) -> Result<()> {
        if self.0.depth.get() != 0 || self.0.disposal.get() != 0 {
            return Err(Error::Reentrancy);
        }
        self.graph(|g| {
            if g.hot.len() != g.cold.len() {
                return Err(Error::InvariantViolation("typed graph invariant"));
            }
            let owned = ownership::verify(g)?;
            let mut tickets = vec![(0usize, 0usize); g.hot.len()];
            for &key in &g.pending {
                if header(g, key).is_ok_and(|h| h.queue == 1) {
                    tickets[key.index as usize].0 += 1;
                }
            }
            for &key in &g.current {
                if header(g, key).is_ok_and(|h| h.queue == 2) {
                    tickets[key.index as usize].1 += 1;
                }
            }
            let mut source_ids = vec![0usize; g.hot.len()];
            let mut pending = 0;
            let mut current = 0;
            for (i, h) in g.hot.iter().enumerate() {
                if !h.alive {
                    if g.cold[i].is_some() {
                        return Err(Error::InvariantViolation("typed graph invariant"));
                    }
                    continue;
                }
                let key = Key {
                    index: i as u32,
                    generation: h.generation,
                };
                let c = g.cold[i]
                    .as_ref()
                    .ok_or(Error::InvariantViolation("typed graph invariant"))?;
                if h.phase != EvaluationPhase::Idle {
                    return Err(Error::Reentrancy);
                }
                if !owned[i] {
                    return Err(Error::InvariantViolation("typed graph invariant"));
                }
                if let Some(scope) = c.execution_owner
                    && ownership::owner(g, scope)?.parent_key() != Some(c.owner)
                {
                    return Err(Error::InvariantViolation("typed graph invariant"));
                }
                if c.scope_deferred && (c.execution_owner.is_some() || c.scope_epoch == 0) {
                    return Err(Error::InvariantViolation("typed graph invariant"));
                }
                if h.queue != 0 && h.kind != Kind::Effect {
                    return Err(Error::InvariantViolation("typed graph invariant"));
                }
                match h.queue {
                    1 => {
                        pending += 1;
                        if tickets[i].0 != 1 {
                            return Err(Error::InvariantViolation("typed graph invariant"));
                        }
                    }
                    2 => {
                        current += 1;
                        if tickets[i].1 != 1 {
                            return Err(Error::InvariantViolation("typed graph invariant"));
                        }
                    }
                    0 => (),
                    _ => return Err(Error::InvariantViolation("typed graph invariant")),
                }
                for (index, s) in c.sources.iter().enumerate() {
                    if !s.live {
                        if h.state != State::Dirty || header(g, s.key).is_ok() {
                            return Err(Error::InvariantViolation("typed graph invariant"));
                        }
                        continue;
                    }
                    header(g, s.key)?;
                    let o = g.cold[s.key.index as usize]
                        .as_ref()
                        .ok_or(Error::InvariantViolation("typed graph invariant"))?
                        .observers
                        .get(s.observer_index)
                        .ok_or(Error::InvariantViolation("typed graph invariant"))?;
                    if o.key != key || o.source_index != index {
                        return Err(Error::InvariantViolation("typed graph invariant"));
                    }
                    if source_ids[s.key.index as usize] == i + 1 {
                        return Err(Error::InvariantViolation("typed graph invariant"));
                    }
                    source_ids[s.key.index as usize] = i + 1;
                }
                for (index, o) in c.observers.iter().enumerate() {
                    header(g, o.key)?;
                    let s = g.cold[o.key.index as usize]
                        .as_ref()
                        .ok_or(Error::InvariantViolation("typed graph invariant"))?
                        .sources
                        .get(o.source_index)
                        .ok_or(Error::InvariantViolation("typed graph invariant"))?;
                    if !s.live || s.key != key || s.observer_index != index {
                        return Err(Error::InvariantViolation("typed graph invariant"));
                    }
                }
            }
            if pending != g.pending_live || current != g.current_live {
                return Err(Error::InvariantViolation("typed graph invariant"));
            }
            Ok(())
        })
    }
}

// Callback-free tracking shared by clean Copy reads and the generic slow path.
// Dedup retains the FIRST revision consumed, including reads after a write.
fn record_read(g: &mut Graph, reader: Key, source: Key) -> Result<()> {
    let h = header(g, source)?;
    let (revision, freshness) = (h.revision, h.freshness);
    record_resolved_read(g, reader, source, revision, freshness)
}
// The source was resolved in this same callback-free graph kernel. The reader
// still needs its OWN generational check: a callback may have disposed it.
fn record_resolved_read(
    g: &mut Graph,
    reader: Key,
    source: Key,
    revision: u64,
    freshness: u64,
) -> Result<()> {
    if header(g, reader).is_err() {
        return Ok(());
    }
    #[cfg(feature = "diagnostics")]
    {
        g.work.tracked_reads = g.work.tracked_reads.saturating_add(1);
    }
    let c = g.cold[reader.index as usize].as_mut().unwrap();
    let prefix = c.tracking_prefix
        && c.sources
            .get(c.reads.len())
            .is_some_and(|s| s.live && s.key == source);
    if prefix || !c.reads.iter().any(|s| s.key == source) {
        if !prefix {
            c.tracking_prefix = false;
        }
        c.reads.push(Source {
            key: source,
            revision,
            freshness,
            observer_index: 0,
            live: true,
        });
    }
    Ok(())
}

fn mark(g: &mut Graph, source: Key) -> u64 {
    for &observer in &g.cold[source.index as usize].as_ref().unwrap().observers {
        g.marks.push((observer.key, State::Dirty));
    }
    drain_marks(g)
}
fn drain_marks(g: &mut Graph) -> u64 {
    #[cfg(feature = "diagnostics")]
    let mut visits = 0;
    while let Some((key, state)) = g.marks.pop() {
        #[cfg(feature = "diagnostics")]
        {
            visits += 1;
            g.work.mark_visits = g.work.mark_visits.saturating_add(1);
        }
        let Ok(h) = header_mut(g, key) else {
            continue;
        };
        if let Some(n) = h.freshness.checked_add(1) {
            h.freshness = n;
        } else {
            g.exhausted = true;
            continue;
        }
        if h.state as u8 >= state as u8 {
            continue;
        }
        h.state = state;
        #[cfg(feature = "diagnostics")]
        {
            g.work.state_changes = g.work.state_changes.saturating_add(1);
        }
        scheduling::enqueue(g, key);
        for &observer in &g.cold[key.index as usize].as_ref().unwrap().observers {
            g.marks.push((observer.key, State::Check));
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        visits
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        0
    }
}

fn unlink(g: &mut Graph, source: Source, reader: Key) {
    if !source.live || header(g, source.key).is_err() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    {
        g.work.edges_removed = g.work.edges_removed.saturating_add(1);
    }
    let observers = &mut g.cold[source.key.index as usize]
        .as_mut()
        .unwrap()
        .observers;
    let removed = observers.swap_remove(source.observer_index);
    assert!(removed.key == reader, "observer backlink");
    let moved = observers.get(source.observer_index).copied();
    if let Some(moved) = moved {
        g.cold[moved.key.index as usize].as_mut().unwrap().sources[moved.source_index]
            .observer_index = source.observer_index;
    }
}

enum Fast<T> {
    Slow,
    Failed(Error),
    Done(bool, Option<T>),
}
unsafe fn execute<T: 'static, C: FnMut(&Runtime) -> Result<T> + 'static>(
    ptr: NonNull<()>,
    rt: &Runtime,
    key: Key,
) -> Result<bool> {
    let node = ptr.cast::<Node<T, C>>();
    let ptr = ptr.cast::<Typed<T>>();
    // SAFETY: descriptor is monomorphized for the pinned allocation's T.
    // Take the callback without retaining a cell reference across user code.
    let mut compute = unsafe { (&mut *node.as_ref().compute.get()).take().expect("compute") };
    let mut outcome = { catch_unwind(AssertUnwindSafe(|| compute(rt))) };
    match &outcome {
        Ok(Err(e)) => rt.record_failure(*e),
        Err(_) => rt.record_failure(Error::Panic),
        _ => (),
    }
    // Fast path: successful memo with a primitive comparator. The comparator is
    // not user code, so liveness, status, the first-read preflight, comparison
    // and publication form ONE graph kernel instead of two. Anything else (dead
    // node, effect, user comparator) leaves everything untouched and takes the
    // general path below.
    if matches!(outcome, Ok(Ok(_))) {
        let Ok(Ok(value)) = outcome else {
            unreachable!()
        };
        let mut candidate = Protected(rt, Some(value));
        let step = rt.graph(|g| {
            let Ok(h) = header(g, key) else {
                return Fast::Slow;
            };
            // SAFETY: header() just proved this generation alive in this kernel.
            let cell = unsafe { ptr.as_ref() };
            if h.kind != Kind::Memo || !cell.equals.is_trusted() {
                return Fast::Slow;
            }
            // Same precedence as the general path: status, then preflight.
            if let Err(error) = rt.check(READ) {
                return Fast::Failed(error);
            }
            for source in &g.cold[key.index as usize].as_ref().unwrap().reads {
                match header(g, source.key) {
                    Ok(h)
                        if h.revision == source.revision
                            && h.freshness == source.freshness
                            && h.state == State::Clean => {}
                    Ok(_) => {
                        return Fast::Failed(Error::InvariantViolation(
                            "memo source changed after first read",
                        ));
                    }
                    Err(error) => return Fast::Failed(error),
                }
            }
            // SAFETY: alive; the primitive comparator runs no user code.
            let changed = unsafe {
                (&*cell.values.get())[cell.current.get()]
                    .as_ref()
                    .is_none_or(|old| !cell.equals.equal(old, candidate.1.as_ref().unwrap()))
            };
            if !changed {
                return Fast::Done(false, None);
            }
            let h = &mut g.hot[key.index as usize];
            let Some(revision) = h.revision.checked_add(1) else {
                return Fast::Failed(Error::CounterExhausted);
            };
            // SAFETY: as in the general publication below.
            let old = unsafe {
                let next = 1 - cell.current.get();
                let values = &mut *cell.values.get();
                values[next] = candidate.1.take();
                let old = values[cell.current.get()].take();
                cell.current.set(next);
                old
            };
            h.revision = revision;
            Fast::Done(true, old)
        });
        match step {
            Fast::Slow => outcome = Ok(Ok(candidate.1.take().unwrap())),
            Fast::Failed(error) => {
                // SAFETY: the kernel proved liveness and no user code ran since.
                unsafe {
                    *node.as_ref().compute.get() = Some(compute);
                }
                return Err(error);
            }
            Fast::Done(changed, old) => {
                // SAFETY: as above.
                unsafe {
                    *node.as_ref().compute.get() = Some(compute);
                }
                if changed {
                    rt.retire(old);
                }
                return Ok(changed);
            }
        }
    }
    // Callback may have disposed this allocation and reused its index. It is
    // legal to retain the raw address, but NEVER dereference it after disposal.
    let (alive, preflight) = rt.graph(|g| {
        let Ok(h) = header(g, key) else {
            return (false, Ok(()));
        };
        let result = (|| {
            if matches!(&outcome, Ok(Ok(_))) && h.kind == Kind::Memo {
                for source in &g.cold[key.index as usize].as_ref().unwrap().reads {
                    let h = header(g, source.key)?;
                    if h.revision != source.revision
                        || h.freshness != source.freshness
                        || h.state != State::Clean
                    {
                        return Err(Error::InvariantViolation(
                            "memo source changed after first read",
                        ));
                    }
                }
            }
            Ok(())
        })();
        (true, result)
    });
    if alive {
        // SAFETY: generational life revalidated; callback cannot substitute the
        // allocation for a live key, and no &Typed<T> crossed user code.
        unsafe {
            *node.as_ref().compute.get() = Some(compute);
        }
    } else {
        // Preserve the original panic if retiring the detached captures also
        // panics. There is no allocation left in which to restore the closure.
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| rt.retire(compute))) {
            if outcome.is_err() {
                discard_panic(p);
            } else {
                outcome = Err(p);
            }
        }
    }
    let candidate = match outcome {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return Err(error),
        Err(panic) => {
            rt.record_failure(Error::Panic);
            resume_unwind(panic)
        }
    };
    let mut candidate = Protected(rt, Some(candidate));
    if !alive {
        return Ok(false);
    }
    rt.check(READ)?;
    // Pure memo completion must not publish a candidate based on a stale first
    // read. Effects deliberately use the separate writable completion protocol.
    // Restore compute and protect the candidate before propagating a saved
    // preflight error; the original compute error/panic still takes precedence.
    preflight?;
    let compare = || unsafe {
        let cell = ptr.as_ref();
        let old = (&*cell.values.get())[cell.current.get()].as_ref();
        old.is_none_or(|old| !cell.equals.equal(old, candidate.1.as_ref().unwrap()))
    };
    // SAFETY: allocation is alive (checked above) and no user code ran since.
    // A primitive comparator is not user code: it cannot panic, poison, shut
    // down or reenter, so neither the guards nor the follow-up check can differ.
    let trusted = unsafe { ptr.as_ref() }.equals.is_trusted();
    let changed = if trusted {
        compare()
    } else {
        let changed = {
            let _caps = Caps::pure(0);
            let _reader = ReaderRuntime::enter(None);
            rt.user(compare)
        };
        rt.check(READ)?;
        changed
    };
    if changed {
        let old = rt.graph(|g| {
            let h = header_mut(g, key)?;
            let revision = h.revision.checked_add(1).ok_or(Error::CounterExhausted)?;
            // SAFETY: the full Key was resolved after equals; no callback or
            // reference to T crosses this kernel. The alternate slot is empty.
            // Preflight overflow BEFORE any publication; retire old T outside
            // the kernel so its destructor can reenter/dispose safely.
            let old = unsafe {
                let cell = ptr.as_ref();
                let next = 1 - cell.current.get();
                let values = &mut *cell.values.get();
                values[next] = candidate.1.take();
                let old = values[cell.current.get()].take();
                cell.current.set(next);
                old
            };
            h.revision = revision;
            Ok(old)
        })?;
        rt.retire(old);
    }
    Ok(changed)
}

unsafe fn destroy<T, C>(ptr: NonNull<()>, rt: Option<&Runtime>) {
    // SAFETY: called exactly once for an allocation paired with this descriptor.
    let mut node = unsafe { Box::from_raw(ptr.cast::<Node<T, C>>().as_ptr()) };
    let a = node.cell.values.get_mut()[0].take();
    let b = node.cell.values.get_mut()[1].take();
    let callback = node.compute.get_mut().take();
    let equals = node.cell.equals;
    let mut first = None;
    capture_drop_record(a, rt, &mut first);
    capture_drop_record(b, rt, &mut first);
    capture_drop_record(callback, rt, &mut first);
    capture_drop_record(equals, rt, &mut first);
    if let Some(panic) = first {
        resume_unwind(panic);
    }
}
type Panic = Box<dyn std::any::Any + Send>;
/// Free known callback-free payloads. An arbitrary Any may itself panic on
/// Drop; retain only those unknown payloads rather than risking double panic.
fn discard_panic(panic: Panic) {
    if panic.is::<&'static str>() || panic.is::<String>() {
        drop(panic);
    } else {
        std::mem::forget(panic);
    }
}
fn capture_drop_record<T>(value: T, rt: Option<&Runtime>, first: &mut Option<Panic>) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
        if let Some(rt) = rt {
            rt.record_teardown_failure(Error::Panic);
        }
        if first.is_none() {
            *first = Some(panic);
        } else {
            discard_panic(panic);
        }
    }
}
fn capture_drop<T>(value: T, first: &mut Option<Panic>) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
        if first.is_none() {
            *first = Some(panic);
        } else {
            discard_panic(panic);
        }
    }
}
struct Protected<'a, T>(&'a Runtime, Option<T>);
impl<T> Drop for Protected<'_, T> {
    fn drop(&mut self) {
        let Some(value) = self.1.take() else {
            return;
        };
        if std::thread::panicking() {
            // Never double-panic while draining an uncommitted candidate.
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.0.retire(value))) {
                discard_panic(panic);
            }
        } else {
            self.0.retire(value);
        }
    }
}
struct Owned<'a>(Cold, Option<&'a Runtime>);
impl Drop for Owned<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.0.descriptor.destroy)(self.0.value, self.1);
        }
    }
}
fn drain(nodes: Vec<Option<Cold>>) {
    let _caps = Caps::enter(0);
    let _reader = ReaderRuntime::enter(None);
    let mut first = None;
    for node in nodes.into_iter().flatten() {
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| drop(Owned(node, None)))) {
            if first.is_none() {
                first = Some(panic);
            } else {
                discard_panic(panic);
            }
        }
    }
    if let Some(panic) = first {
        resume_unwind(panic);
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        let mut panic = None;
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| {
            drain(std::mem::take(&mut self.graph.get_mut().cold))
        })) {
            panic = Some(p);
        }
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| {
            ownership::release_owners(self.graph.get_mut())
        })) {
            if panic.is_none() {
                panic = Some(p);
            } else {
                discard_panic(p);
            }
        }
        let _caps = Caps::enter(0);
        capture_drop(self.hook.get_mut().take(), &mut panic);
        if let Some(p) = panic {
            resume_unwind(p);
        }
    }
}
/// Node slots reserved by a new runtime, so that small graphs never grow by doubling.
const RESERVE_NODES: usize = 128;
