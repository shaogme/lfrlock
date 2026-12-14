use crate::{
    Accelerated, Backend, BarrierError, CommittedError, EditGuard, Portable, ReadGuard, WriteGuard,
    error::{after_publish, committed},
    sync::{Arc, Mutex},
};
use core::fmt;
use smr_swap::{LocalReader, ReaderFactory, SmrSwap};

#[cfg(all(test, not(swmr_loom)))]
mod tests;

/// A registered snapshot reader and a handle to the shared, serialized writer.
///
/// Clone once per worker or share an [`LfrLockFactory`]. Cloning registers an
/// independent reader; it does not clone `T`. For `T: Send + Sync`, a handle is
/// `Send` but not `Sync`. Read guards stay on their originating thread.
///
/// ```compile_fail,E0747
/// type Legacy = lfrlock::LfrLock<u32, true>;
/// ```
/// ```compile_fail,E0277
/// fn share<T: Sync>() {}
/// share::<lfrlock::LfrLock<u32>>();
/// ```
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<lfrlock::ReadGuard<'static, u32>>();
/// ```
/// ```compile_fail,E0277
/// fn share<T: Sync>() {}
/// share::<lfrlock::ReadGuard<'static, u32>>();
/// ```
///
/// Only Portable supports ordinary writes and auto-commit.
/// ```compile_fail,E0599
/// fn wrong(lock: &lfrlock::LfrLock<u32, lfrlock::Accelerated>) {
///     lock.store(1);
/// }
/// ```
/// ```compile_fail,E0599
/// fn wrong(lock: &lfrlock::LfrLock<u32, lfrlock::Accelerated>) {
///     let _guard = lock.write();
/// }
/// ```
pub struct LfrLock<T: 'static, B: Backend = Portable> {
    swap: Arc<Mutex<SmrSwap<T, B>>>,
    local: LocalReader<T, B>,
}

impl<T> LfrLock<T> {
    /// Use Portable barriers without probing the OS.
    pub fn new(initial: T) -> Self {
        Self::with_backend(initial, Portable)
    }

    /// Publish a replacement and retire the old value.
    #[inline]
    pub fn store(&self, new_value: T) {
        self.swap.lock().store(new_value);
    }

    /// Return a clone of the previous value and publish the replacement.
    #[inline]
    pub fn swap(&self, new_value: T) -> T
    where
        T: Clone,
    {
        self.swap.lock().swap(new_value)
    }

    /// Run `f` once on the current value and publish its result.
    #[inline]
    pub fn update<F: FnOnce(&T) -> T>(&self, f: F) {
        self.swap.lock().update(f);
    }

    /// Publish `f(current)` and return a guard to that exact publication.
    #[inline]
    pub fn update_and_fetch<F: FnOnce(&T) -> T>(&self, f: F) -> ReadGuard<'_, T> {
        self.try_update_and_fetch(f)
            .expect("the portable barrier is infallible")
    }

    /// Publish `f(current)` and return a guard to the value passed to `f`.
    #[inline]
    pub fn fetch_and_update<F: FnOnce(&T) -> T>(&self, f: F) -> ReadGuard<'_, T> {
        self.try_fetch_and_update(f)
            .expect("the portable barrier is infallible")
    }

    /// Reclaim eligible retired values without publishing a new one.
    pub fn collect(&self) {
        self.swap.lock().collect();
    }

    /// Copy the current value under the writer mutex. The [`WriteGuard`]
    /// publishes it on drop, **even during unwinding**. Use [`Self::edit`]
    /// for explicit commit. Panics on version exhaustion before returning.
    #[inline]
    pub fn write(&self) -> WriteGuard<'_, T>
    where
        T: Clone,
    {
        WriteGuard::new(self.swap.lock())
    }

    /// Like [`Self::write`], but return `None` without cloning if busy.
    #[inline]
    pub fn try_write(&self) -> Option<WriteGuard<'_, T>>
    where
        T: Clone,
    {
        self.swap.try_lock().map(WriteGuard::new)
    }
}

impl<T> LfrLock<T, Accelerated> {
    /// Probe system support. On failure no lock is created and `initial` is
    /// dropped. For fallback probe [`Accelerated::try_init`] before moving it.
    pub fn try_new_accelerated(initial: T) -> Result<Self, BarrierError> {
        Ok(Self::with_backend(initial, Accelerated::try_init()?))
    }
}

impl<T, B: Backend> LfrLock<T, B> {
    /// Use this backend for the writer and every reader it creates.
    pub fn with_backend(initial: T, backend: B) -> Self {
        let swap = SmrSwap::with_backend(initial, backend);
        let local = swap.local_reader();
        Self {
            swap: Arc::new(Mutex::new(swap)),
            local,
        }
    }

    /// Publish a replacement. **Err means committed**: automatic reclamation
    /// failed. Only retry [`Self::try_collect`]. This waits for the writer mutex.
    #[inline]
    pub fn try_store(&self, new_value: T) -> Result<(), BarrierError> {
        after_publish(self.swap.lock().try_store(new_value))
    }

    /// Run `f` once under the writer mutex. A panic in `f` precedes publication;
    /// `Err` means the result was published but automatic reclamation failed.
    #[inline]
    pub fn try_update<F: FnOnce(&T) -> T>(&self, f: F) -> Result<(), BarrierError> {
        after_publish(self.swap.lock().try_update(f))
    }

    /// Clone the old value once before publication. On reclamation failure
    /// the error owns that same clone. Do not replay the write.
    #[inline]
    pub fn try_swap(&self, new_value: T) -> Result<T, CommittedError<T>>
    where
        T: Clone,
    {
        let (status, old) = match self.swap.lock().try_swap(new_value) {
            Ok(old) => (Ok(()), old),
            Err(failure) => {
                let (error, old) = failure.into_parts();
                (Err(error), old)
            }
        };
        committed(after_publish(status), old)
    }

    /// Pin this update's new value before releasing the writer mutex.
    /// If collection failed, the error owns that guard. Do not replay `f`.
    #[inline]
    pub fn try_update_and_fetch<F: FnOnce(&T) -> T>(
        &self,
        f: F,
    ) -> Result<ReadGuard<'_, T, B>, CommittedError<ReadGuard<'_, T, B>>> {
        let mut writer = self.swap.lock();
        // Even an Err means we committed. Pin this publication, not the next
        // writer's. The local slot outlives the mutex guard.
        let status = after_publish(writer.try_update(f));
        let new = self.local.load();
        drop(writer);
        committed(status, new)
    }

    /// Pin the exact input to `f` under the writer mutex, then publish once.
    /// If collection failed, the error owns that original guard.
    #[inline]
    pub fn try_fetch_and_update<F: FnOnce(&T) -> T>(
        &self,
        f: F,
    ) -> Result<ReadGuard<'_, T, B>, CommittedError<ReadGuard<'_, T, B>>> {
        let mut writer = self.swap.lock();
        let old = self.local.load();
        let status = after_publish(writer.try_update(f));
        drop(writer);
        committed(status, old)
    }

    /// Reclaim eligible retired values under the writer mutex. Retryable;
    /// no new version is published. Success need not empty the queue.
    pub fn try_collect(&self) -> Result<(), BarrierError> {
        self.swap.lock().try_collect()
    }

    /// Hold the writer mutex and edit a clone. Only [`EditGuard::commit`]
    /// publishes it. Uncommitted drafts are discarded, including on unwind.
    #[inline]
    pub fn edit(&self) -> EditGuard<'_, T, B>
    where
        T: Clone,
    {
        EditGuard::new(self.swap.lock())
    }

    /// Like [`Self::edit`], but return `None` without cloning if busy.
    #[inline]
    pub fn try_edit(&self) -> Option<EditGuard<'_, T, B>>
    where
        T: Clone,
    {
        self.swap.try_lock().map(EditGuard::new)
    }

    /// Pin a snapshot without taking the writer mutex. A nested read can
    /// observe a newer object with the same protection lower bound.
    #[inline]
    pub fn read(&self) -> ReadGuard<'_, T, B> {
        self.local.load()
    }

    /// Project a pinned snapshot without holding the writer mutex.
    #[inline]
    pub fn map<F: FnOnce(&T) -> U, U>(&self, f: F) -> U {
        self.local.map(f)
    }

    /// Return a guard to the snapshot if it satisfies `f`.
    #[inline]
    pub fn filter<F: FnOnce(&T) -> bool>(&self, f: F) -> Option<ReadGuard<'_, T, B>> {
        self.local.filter(f)
    }

    /// Clone a pinned snapshot.
    #[inline]
    pub fn get(&self) -> T
    where
        T: Clone,
    {
        self.local.load_cloned()
    }

    /// Share the writer and the ability to register new reader slots.
    pub fn factory(&self) -> LfrLockFactory<T, B> {
        LfrLockFactory {
            swap: self.swap.clone(),
            reader: self.local.reader_factory(),
        }
    }
}

impl<T: Default> Default for LfrLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for LfrLock<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: fmt::Debug, B: Backend> fmt::Debug for LfrLock<T, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LfrLock")
            .field("data", &*self.read())
            .finish()
    }
}

impl<T, B: Backend> Clone for LfrLock<T, B> {
    fn clone(&self) -> Self {
        Self {
            swap: self.swap.clone(),
            local: self.local.clone(),
        }
    }
}

/// A shareable handle to one writer and its reader registry. For
/// `T: Send + Sync`, the factory is `Send + Sync`. Cloning the factory
/// does not register a reader; [`Self::create`] does.
pub struct LfrLockFactory<T: 'static, B: Backend = Portable> {
    swap: Arc<Mutex<SmrSwap<T, B>>>,
    reader: ReaderFactory<T, B>,
}

impl<T> LfrLockFactory<T> {
    /// Construct a Portable factory without probing the OS.
    pub fn new(initial: T) -> Self {
        Self::with_backend(initial, Portable)
    }
}

impl<T> LfrLockFactory<T, Accelerated> {
    /// Probe the OS and construct an accelerated factory. Failure drops
    /// `initial`; probe [`Accelerated::try_init`] first if fallback is needed.
    pub fn try_new_accelerated(initial: T) -> Result<Self, BarrierError> {
        Ok(Self::with_backend(initial, Accelerated::try_init()?))
    }
}

impl<T, B: Backend> LfrLockFactory<T, B> {
    /// Create a factory using one concrete, already selected backend.
    pub fn with_backend(initial: T, backend: B) -> Self {
        let swap = SmrSwap::with_backend(initial, backend);
        let reader = swap.reader_factory();
        Self {
            swap: Arc::new(Mutex::new(swap)),
            reader,
        }
    }

    /// Register an independent local reader sharing the same writer.
    pub fn create(&self) -> LfrLock<T, B> {
        LfrLock {
            swap: self.swap.clone(),
            local: self.reader.local_reader(),
        }
    }
}

impl<T, B: Backend> Clone for LfrLockFactory<T, B> {
    fn clone(&self) -> Self {
        Self {
            swap: self.swap.clone(),
            reader: self.reader.clone(),
        }
    }
}
