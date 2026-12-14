use crate::{Backend, BarrierError, Portable, error::after_publish, sync::MutexGuard};
use core::{
    marker::PhantomData,
    ops::{Deref, DerefMut},
};
use smr_swap::SmrSwap;

/// A Portable-only draft, published once on drop **even while unwinding**.
/// Dropping an unmodified guard still publishes a clone. Use [`EditGuard`]
/// for explicit commit. Do not reenter a writer or hold this guard across await.
///
/// All writer guards stay on the acquiring thread, even with `spin`.
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<lfrlock::WriteGuard<'static, u32>>();
/// ```
/// ```compile_fail,E0277
/// fn share<T: Sync>() {}
/// share::<lfrlock::WriteGuard<'static, u32>>();
/// ```
#[must_use = "dropping a write guard publishes its draft"]
pub struct WriteGuard<'a, T: 'static> {
    writer: MutexGuard<'a, SmrSwap<T>>,
    draft: Option<T>,
    _local: PhantomData<*mut ()>,
}

fn check_version(version: usize) {
    assert!(
        version < usize::MAX - 1,
        "version exhausted; replace this LfrLock"
    );
}

#[cfg(all(test, not(swmr_loom)))]
#[test]
fn automatic_guard_checks_the_last_admissible_version() {
    check_version(usize::MAX - 2);
    assert!(std::panic::catch_unwind(|| check_version(usize::MAX - 1)).is_err());
}

impl<'a, T: Clone> WriteGuard<'a, T> {
    pub(crate) fn new(writer: MutexGuard<'a, SmrSwap<T>>) -> Self {
        // No intervening writer can exhaust the version before our Drop.
        // Avoid a predictable panic while already unwinding.
        check_version(writer.version());
        let draft = Some(writer.get().clone());
        Self {
            writer,
            draft,
            _local: PhantomData,
        }
    }
}

impl<T> Deref for WriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.draft.as_ref().expect("draft exists until drop")
    }
}

impl<T> DerefMut for WriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.draft.as_mut().expect("draft exists until drop")
    }
}

impl<T> Drop for WriteGuard<'_, T> {
    fn drop(&mut self) {
        self.writer
            .store(self.draft.take().expect("draft exists until drop"));
    }
}

/// A draft that holds the writer mutex until committed or discarded.
/// Dropping it, including on unwind, does not publish it. Discard cannot undo
/// external effects or modifications through shared interior state.
/// Do not reenter a writer or hold this guard across await.
///
/// ```compile_fail,E0382
/// let lock = lfrlock::LfrLock::new(0);
/// let edit = lock.edit();
/// edit.commit().unwrap();
/// edit.commit().unwrap(); // consumed
/// ```
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<lfrlock::EditGuard<'static, u32>>();
/// ```
/// ```compile_fail,E0277
/// fn share<T: Sync>() {}
/// share::<lfrlock::EditGuard<'static, u32>>();
/// ```
#[must_use = "call commit to publish the draft, or discard to abandon it"]
pub struct EditGuard<'a, T: 'static, B: Backend = Portable> {
    // On discard or unwind, release the mutex before dropping user data.
    writer: MutexGuard<'a, SmrSwap<T, B>>,
    draft: T,
    _local: PhantomData<*mut ()>,
}

impl<'a, T: Clone, B: Backend> EditGuard<'a, T, B> {
    pub(crate) fn new(writer: MutexGuard<'a, SmrSwap<T, B>>) -> Self {
        let draft = writer.get().clone();
        Self {
            writer,
            draft,
            _local: PhantomData,
        }
    }
}

impl<T, B: Backend> EditGuard<'_, T, B> {
    /// Publish exactly once. On `Err`, the value is **already visible**:
    /// retry only [`crate::LfrLock::try_collect`]. Version exhaustion panics
    /// before publication.
    pub fn commit(mut self) -> Result<(), BarrierError> {
        after_publish(self.writer.try_store(self.draft))
    }

    /// Release the mutex and discard the draft without publishing it.
    pub fn discard(self) {}
}

impl<T, B: Backend> Deref for EditGuard<'_, T, B> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.draft
    }
}

impl<T, B: Backend> DerefMut for EditGuard<'_, T, B> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.draft
    }
}
