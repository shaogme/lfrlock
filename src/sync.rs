//! Keep native mutex selection separate from the whole-graph Loom model.

#[cfg(all(not(swmr_loom), not(feature = "std")))]
pub(crate) use alloc::sync::Arc;
#[cfg(swmr_loom)]
pub(crate) use loom::sync::Arc;
#[cfg(all(not(swmr_loom), feature = "std"))]
pub(crate) use std::sync::Arc;

#[cfg(all(not(swmr_loom), feature = "parking_lot"))]
pub(crate) use parking_lot::{Mutex, MutexGuard};
#[cfg(all(not(swmr_loom), not(feature = "std"), feature = "spin"))]
pub(crate) use spin::{Mutex, MutexGuard};

#[cfg(any(swmr_loom, all(feature = "std", not(feature = "parking_lot"))))]
pub(crate) use recover::{Mutex, MutexGuard};

// std and Loom have the same lock signatures. Preserve the original policy:
// expose contention as None, but do not turn an earlier panic into a busy lock.
#[cfg(any(swmr_loom, all(feature = "std", not(feature = "parking_lot"))))]
mod recover {
    #[cfg(swmr_loom)]
    pub(crate) use loom::sync::{Mutex as RawMutex, MutexGuard};
    #[cfg(not(swmr_loom))]
    pub(crate) use std::sync::{Mutex as RawMutex, MutexGuard};
    use std::sync::{PoisonError, TryLockError};

    pub(crate) struct Mutex<T>(RawMutex<T>);

    impl<T> Mutex<T> {
        pub(crate) fn new(value: T) -> Self {
            Self(RawMutex::new(value))
        }

        #[inline]
        pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner)
        }

        #[inline]
        pub(crate) fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
            match self.0.try_lock() {
                Ok(guard) => Some(guard),
                Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            }
        }
    }
}
