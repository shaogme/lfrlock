#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(not(swmr_loom), doc = include_str!("../README.md"))]
#![cfg_attr(
    swmr_loom,
    doc = "Portable locks modeled with Loom. Use only inside a model."
)]
#![forbid(unsafe_code)]

#[cfg(all(swmr_loom, not(feature = "loom")))]
compile_error!("--cfg swmr_loom requires --features loom");
#[cfg(not(any(feature = "std", feature = "spin")))]
compile_error!("enable either std or spin to select a writer mutex");

#[cfg(not(feature = "std"))]
extern crate alloc;
#[cfg(all(not(feature = "std"), test))]
extern crate std;

#[cfg(any(feature = "std", feature = "spin"))]
mod error;
#[cfg(any(feature = "std", feature = "spin"))]
mod guards;
#[cfg(any(feature = "std", feature = "spin"))]
mod lock;
#[cfg(any(feature = "std", feature = "spin"))]
mod sync;

#[cfg(any(feature = "std", feature = "spin"))]
pub use {
    error::CommittedError,
    guards::{EditGuard, WriteGuard},
    lock::{LfrLock, LfrLockFactory},
    smr_swap::{Accelerated, Backend, BarrierError, Portable, ReadGuard},
};
