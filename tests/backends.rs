#![cfg(not(any(swmr_loom, miri)))]

use lfrlock::{Accelerated, Backend, LfrLock, LfrLockFactory, Portable};
use std::{
    env,
    sync::{Arc, Barrier},
    thread,
};

// The upper bound keeps this practical even on a system where a global OS
// barrier is expensive. Every phase exercises automatic and explicit scans.
const WRITES: usize = 256;
const READS: usize = 4096;

fn exercise<B: Backend + 'static>(backend: B) {
    let lock = LfrLock::with_backend(0usize, backend);
    let input = lock.try_swap(1).unwrap();
    assert_eq!(input, 0);
    lock.try_store(2).unwrap();
    *lock.edit() += 42; // discarded
    assert_eq!(lock.get(), 2);
    let mut edit = lock.try_edit().unwrap();
    *edit += 1;
    edit.commit().unwrap();
    assert_eq!(lock.get(), 3);
    let start = Arc::new(Barrier::new(3));
    let factory = lock.factory();
    // Hold the first snapshot across an automatic collection and at least
    // one manual collection; other readers still see fresher publications.
    let first = lock.read();
    let writer = |fetch_old: bool| {
        let factory = factory.clone();
        let start = start.clone();
        thread::spawn(move || {
            let local = factory.create();
            start.wait();
            let mut inputs = Vec::with_capacity(WRITES);
            for _ in 0..WRITES {
                let mut input = None;
                let increment = |v: &usize| {
                    input = Some(*v);
                    v + 1
                };
                let snapshot = if fetch_old {
                    local.try_fetch_and_update(increment).unwrap()
                } else {
                    local.try_update_and_fetch(increment).unwrap()
                };
                let before = input.unwrap();
                assert_eq!(*snapshot, before + usize::from(!fetch_old));
                inputs.push(before);
            }
            local.try_collect().unwrap();
            inputs
        })
    };
    let a = writer(true);
    let b = writer(false);
    start.wait();
    let mut seen = 3;
    let reader = factory.create();
    for _ in 0..READS {
        let next = *reader.read();
        assert!((seen..=3 + 2 * WRITES).contains(&next));
        seen = next;
    }
    let mut inputs = a.join().unwrap();
    inputs.extend(b.join().unwrap());
    inputs.sort_unstable();
    assert!(inputs.into_iter().eq(3..3 + 2 * WRITES));
    assert_eq!(*first, 3);
    drop(first);
    lock.try_collect().unwrap();
    // With the long-lived pin released, race shorter pins against calls
    // which really reclaim retired values.
    let peer = lock.clone();
    let run = thread::spawn(move || {
        for _ in 0..WRITES {
            peer.try_update(|v| v + 1).unwrap();
        }
        peer.try_collect().unwrap();
    });
    for _ in 0..READS {
        let value = *reader.read();
        assert!((3 + 2 * WRITES..=3 + 3 * WRITES).contains(&value));
    }
    run.join().unwrap();
    assert_eq!(lock.get(), 3 + 3 * WRITES);
    eprintln!(
        "{} snapshot reads, {} concurrent writes, no barrier failures",
        2 * READS,
        3 * WRITES
    );
}

#[test]
fn portable() {
    exercise(Portable);
}

#[test]
fn accelerated_or_explicit_fallback() {
    eprintln!("available CPUs: {:?}", thread::available_parallelism());
    match Accelerated::try_init() {
        Ok(backend) => {
            eprintln!("accelerated: {:?}", backend.kind());
            let lock = LfrLock::try_new_accelerated(0).unwrap();
            let factory = LfrLockFactory::try_new_accelerated(1).unwrap();
            assert_eq!(lock.get(), 0);
            assert_eq!(factory.create().get(), 1);
            exercise(backend);
        }
        Err(reason) => {
            eprintln!("NOT an accelerated pass; falling back to Portable: {reason}");
            assert!(LfrLock::try_new_accelerated(0).is_err());
            assert!(LfrLockFactory::try_new_accelerated(0).is_err());
            assert_eq!(LfrLock::with_backend(2, Portable).get(), 2);
            assert!(
                env::var_os("LFRLOCK_REQUIRE_ACCELERATED").is_none(),
                "acceleration required: {reason}"
            );
        }
    }
}
