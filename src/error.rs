use crate::BarrierError;
use core::{error::Error, fmt};

/// The write **committed**, but automatic reclamation failed.
///
/// Recover the normal result (a guard or an old-value clone) with
/// [`Self::into_parts`]. Release guards before retrying [`crate::LfrLock::try_collect`].
/// Do not replay the write. Formatting never inspects the application value.
pub struct CommittedError<R> {
    error: BarrierError,
    output: R,
}

impl<R> CommittedError<R> {
    /// The barrier error after publication.
    pub fn error(&self) -> &BarrierError {
        &self.error
    }

    /// Recover both the barrier error and the original return value.
    pub fn into_parts(self) -> (BarrierError, R) {
        (self.error, self.output)
    }
}

impl<R> fmt::Debug for CommittedError<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommittedError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<R> fmt::Display for CommittedError<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "write committed; automatic reclamation failed: {}",
            self.error
        )
    }
}

impl<R> Error for CommittedError<R> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

#[cfg(all(test, not(swmr_loom)))]
std::thread_local! {
    pub(crate) static FAILURE: core::cell::Cell<Option<BarrierError>> = const { core::cell::Cell::new(None) };
}

// Tests inject an error only *after* a real publication. This checks the
// wrapper's recovery protocol, not the OS or the upstream reclamation logic.
#[inline]
pub(crate) fn after_publish(status: Result<(), BarrierError>) -> Result<(), BarrierError> {
    #[cfg(all(test, not(swmr_loom)))]
    if let Some(error) = FAILURE.take() {
        return status.and(Err(error));
    }
    status
}

#[inline]
pub(crate) fn committed<R>(
    status: Result<(), BarrierError>,
    output: R,
) -> Result<R, CommittedError<R>> {
    match status {
        Ok(()) => Ok(output),
        Err(error) => Err(CommittedError { error, output }),
    }
}
