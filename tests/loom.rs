//! Model the writer mutex, reader registration and the entire Portable path.
//! RUSTFLAGS='--cfg swmr_loom' RUSTDOCFLAGS='--cfg swmr_loom' \
//!     cargo test --locked --features loom --test loom -- --nocapture
#![cfg(all(swmr_loom, feature = "loom"))]

use lfrlock::{LfrLock, LfrLockFactory};
use loom::{model::Builder, sync::Arc, thread};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

// This out-of-model counter observes the number of executions only. No
// synchronization or control flow in the model depends on its value.
fn check(name: &str, run: impl Fn() + Send + Sync + 'static) {
    const PREEMPTIONS: usize = 2;
    let mut model = Builder::new();
    model.preemption_bound = Some(PREEMPTIONS);
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let executions = count.clone();
    model.check(move || {
        run();
        executions.fetch_add(1, Relaxed);
    });
    eprintln!(
        "{name}: {} executions, <= {PREEMPTIONS} preemptions",
        count.load(Relaxed)
    );
}

#[test]
fn fetches_match_their_own_update() {
    check("fetches", || {
        let a = LfrLock::new(0);
        let b = a.clone();
        let worker = thread::spawn(move || {
            let mut input = None;
            let old = b.fetch_and_update(|v| {
                input = Some(*v);
                v + 1
            });
            assert_eq!(Some(*old), input);
            *old
        });
        let mut output = None;
        let new = a.update_and_fetch(|v| {
            thread::yield_now(); // Let the other writer queue before this publication.
            output = Some(v + 1);
            v + 1
        });
        assert_eq!(Some(*new), output);
        // Joining with the returned guard live also tests that its writer
        // mutex was released and the snapshot survives a later publication.
        let other_input = worker.join().unwrap();
        assert_eq!(*new + other_input, 2);
        assert_eq!(*a.read(), 2);
    });
}

#[test]
fn factory_registers_independent_readers() {
    check("factory", || {
        let factory = LfrLockFactory::new(0);
        let peer = factory.clone();
        let worker = thread::spawn(move || {
            let local = peer.create();
            let old = local.read();
            assert!(*old == 0 || *old == 1);
            let mut draft = local.edit();
            *draft += 2;
            draft.commit().unwrap();
            assert!(*local.read() >= 2);
            assert!(*old <= 1);
        });
        let local = factory.create();
        local.update(|v| v + 1);
        worker.join().unwrap();
        assert_eq!(*local.read(), 3);
    });
}

#[test]
fn pinned_retired_value_survives_collection() {
    check("collection", || {
        use loom::sync::atomic::{AtomicBool, Ordering::SeqCst};

        struct Tracked(usize, Option<Arc<AtomicBool>>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                if let Some(flag) = &self.1 {
                    assert!(!flag.swap(true, SeqCst));
                }
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let a = LfrLock::new(Tracked(0, Some(dropped.clone())));
        let b = a.clone();
        let old = a.read();
        for i in 1..=4 {
            a.store(Tracked(i, None));
        }
        let worker = thread::spawn(move || {
            // The fifth retirement triggers the automatic scan.
            b.store(Tracked(5, None));
            b.try_collect().unwrap();
        });
        assert_eq!(old.0, 0);
        assert!(!dropped.load(SeqCst));
        drop(old);
        worker.join().unwrap();
        assert_eq!(a.read().0, 5);
        a.collect();
        assert!(dropped.load(SeqCst));
    });
}

#[test]
fn modeled_probe_exposes_failure_before_readers_are_admitted() {
    use lfrlock::{Accelerated, BarrierError, Portable};

    check("probe", || {
        let config = String::from("initial");
        assert!(matches!(
            Accelerated::try_init(),
            Err(BarrierError::Unsupported)
        ));
        assert!(matches!(
            LfrLockFactory::try_new_accelerated(0),
            Err(BarrierError::Unsupported)
        ));
        assert!(matches!(
            LfrLock::try_new_accelerated(0),
            Err(BarrierError::Unsupported)
        ));
        let local = LfrLockFactory::with_backend(config, Portable).create();
        assert_eq!(*local.read(), "initial");
    });
}
