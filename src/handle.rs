use std::{fmt, hash::Hash, hash::Hasher};

use typed_runtime::{Handle, Kind};

use crate::{Runtime, RuntimeError};

macro_rules! handle_debug {
    ($name:ident $(<$t:ident>)?) => {
        impl$(<$t>)? fmt::Debug for $name$(<$t>)? {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.0).finish()
            }
        }
    };
}

/// Written by hand so that the bounds do not depend on the value type.
macro_rules! handle_traits {
    ($name:ident<$t:ident>) => {
        handle_debug!($name<$t>);

        impl<$t> Copy for $name<$t> {}

        impl<$t> Clone for $name<$t> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<$t> PartialEq for $name<$t> {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }

        impl<$t> Eq for $name<$t> {}

        impl<$t> Hash for $name<$t> {
            fn hash<H: Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }
    };
}

macro_rules! typed_handle {
    ($name:ident, $kind:expr, $description:literal) => {
        #[doc = $description]
        pub struct $name<T: 'static>(pub(crate) Handle<T>);

        handle_traits!($name<T>);

        impl<T> $name<T> {
            /// Checks runtime, generation, life, node kind and stored value type.
            /// Does not read a value, evaluate a computation or create an edge.
            pub fn validate(self, runtime: &Runtime) -> Result<(), RuntimeError> {
                runtime.engine().validate(self.0, $kind)
            }

            /// Tracked temporary read. Reactive operations are forbidden during
            /// the callback, and the borrowed reference cannot escape it.
            pub fn try_with<R>(
                self,
                runtime: &Runtime,
                callback: impl FnOnce(&T) -> R,
            ) -> Result<R, RuntimeError> {
                runtime.engine().with(self.0, callback)
            }

            /// Fresh temporary read without creating an external tracking edge.
            pub fn try_peek_with<R>(
                self,
                runtime: &Runtime,
                callback: impl FnOnce(&T) -> R,
            ) -> Result<R, RuntimeError> {
                runtime.engine().peek_with(self.0, callback)
            }

            /// Explicitly copies a small value. No owning snapshot is created.
            pub fn try_get_copy(self, runtime: &Runtime) -> Result<T, RuntimeError>
            where
                T: Copy,
            {
                runtime.engine().get(self.0)
            }

            pub fn try_peek_copy(self, runtime: &Runtime) -> Result<T, RuntimeError>
            where
                T: Copy,
            {
                runtime.engine().peek(self.0)
            }

            /// Explicitly invokes T::clone under the borrowed-read restrictions.
            pub fn try_get_cloned(self, runtime: &Runtime) -> Result<T, RuntimeError>
            where
                T: Clone,
            {
                runtime.engine().get_cloned(self.0)
            }

            pub fn try_peek_cloned(self, runtime: &Runtime) -> Result<T, RuntimeError>
            where
                T: Clone,
            {
                runtime.engine().peek_cloned(self.0)
            }
        }
    };
}

typed_handle!(Signal, Kind::Signal, "Typed non-owning signal handle.");
typed_handle!(Memo, Kind::Memo, "Typed non-owning memo handle.");

impl<T> Signal<T> {
    /// Publishes immediately if the configured comparator considers it different.
    /// Comparisons and destructors run outside graph borrows. No effect executes.
    pub fn try_set(self, runtime: &Runtime, value: T) -> Result<(), RuntimeError> {
        runtime.engine().set(self.0, value)
    }
}

impl<T: Clone> Signal<T> {
    /// Clones a working copy outside graph borrows with reactive operations
    /// forbidden during Clone, then edits and publishes it under Updating permissions.
    /// A reentrant change returns UpdateConflict; disposal returns InvalidHandle.
    /// The callback is never retried and its external effects are not rolled back.
    /// Internal snapshot capture is untracked; explicit callback reads may track.
    pub fn try_update_cloned(
        self,
        runtime: &Runtime,
        callback: impl FnOnce(&mut T),
    ) -> Result<(), RuntimeError> {
        runtime.engine().update_cloned(self.0, callback)
    }
}

/// Non-owning effect handle.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectHandle(pub(crate) Handle<()>);

handle_debug!(EffectHandle);

impl EffectHandle {
    /// Validates this non-owning handle without executing callbacks.
    pub fn validate(self, runtime: &Runtime) -> Result<(), RuntimeError> {
        runtime.engine().validate(self.0, Kind::Effect)
    }
}

/// Non-owning explicit lifetime scope handle.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OwnerHandle(pub(crate) typed_runtime::OwnerHandle);

handle_debug!(OwnerHandle);

impl OwnerHandle {
    /// Validates this non-owning handle without executing callbacks.
    pub fn validate(self, runtime: &Runtime) -> Result<(), RuntimeError> {
        runtime.engine().validate_owner(self.0)
    }
}
