use super::*;
use crate::error::FAILURE;
use core::{cell::Cell, error::Error};
use std::{
    format,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
};

const FAILURE_KIND: BarrierError = BarrierError::HeavyBarrierFailed(5);

fn fail_next_publication() {
    assert_eq!(FAILURE.replace(Some(FAILURE_KIND)), None);
}

fn check_one_commit<T>(lock: &LfrLock<T>) {
    assert_eq!(FAILURE.take(), None);
    assert_eq!(lock.local.version(), 1);
    lock.try_collect().unwrap();
    assert_eq!(lock.local.version(), 1);
}

#[test]
fn store_update_and_explicit_commit_are_not_replayed() {
    let lock = LfrLock::new(0);
    fail_next_publication();
    assert_eq!(lock.try_store(1), Err(FAILURE_KIND));
    check_one_commit(&lock);
    assert_eq!(lock.get(), 1);

    let lock = LfrLock::new(8);
    let mut calls = 0;
    fail_next_publication();
    assert_eq!(
        lock.try_update(|old| {
            calls += 1;
            old + 1
        }),
        Err(FAILURE_KIND)
    );
    check_one_commit(&lock);
    assert_eq!((calls, lock.get()), (1, 9));

    let lock = LfrLock::new(11);
    let mut draft = lock.edit();
    *draft += 1;
    fail_next_publication();
    assert_eq!(draft.commit(), Err(FAILURE_KIND));
    check_one_commit(&lock);
    assert_eq!(lock.get(), 12);
}

struct Counted(&'static str, Rc<Cell<usize>>);

impl Clone for Counted {
    fn clone(&self) -> Self {
        self.1.set(self.1.get() + 1);
        Self(self.0, self.1.clone())
    }
}

#[test]
fn swap_error_preserves_the_single_clone_and_does_not_format_it() {
    let clones = Rc::new(Cell::new(0));
    let lock = LfrLock::new(Counted("private", clones.clone()));
    fail_next_publication();
    let Err(error) = lock.try_swap(Counted("replacement", clones.clone())) else {
        panic!("expected a committed error");
    };
    assert_eq!(error.error(), &FAILURE_KIND);
    assert!(error.source().is_some());
    assert!(!format!("{error:?} {error}").contains("private"));
    let (failure, output) = error.into_parts();
    assert_eq!(failure, FAILURE_KIND);
    assert_eq!(output.0, "private");
    check_one_commit(&lock);
    assert_eq!(lock.read().0, "replacement");
    assert_eq!(clones.get(), 1);
}

#[test]
fn fetch_errors_keep_the_right_guard_without_holding_the_mutex() {
    for fetch_old in [true, false] {
        let lock = LfrLock::new(21);
        let peer = lock.factory().create();
        let mut calls = 0;
        let update = |n: &usize| {
            calls += 1;
            n * 2
        };
        fail_next_publication();
        let result = if fetch_old {
            lock.try_fetch_and_update(update)
        } else {
            lock.try_update_and_fetch(update)
        };
        let (error, guard) = result.unwrap_err().into_parts();
        assert_eq!(error, FAILURE_KIND);
        assert_eq!(calls, 1);
        assert_eq!(lock.local.version(), 1);
        assert_eq!(lock.get(), 42);
        let mut next = peer.try_edit().expect("released after the error");
        *next = 99;
        next.commit().unwrap();
        assert_eq!(*guard, if fetch_old { 21 } else { 42 });
        drop(guard);
        lock.try_collect().unwrap();
        assert_eq!(lock.local.version(), 2);
        assert_eq!(lock.get(), 99);
    }
}

#[test]
fn no_clone_on_contention_and_unchanged_write_still_commits() {
    let clones = Rc::new(Cell::new(0));
    let lock = LfrLock::new(Counted("original", clones.clone()));
    let peer = lock.clone();
    let write = lock.write();
    assert!(peer.try_write().is_none());
    assert!(peer.try_edit().is_none());
    assert_eq!(clones.get(), 1);
    assert!(!lock.local.is_pinned());
    drop(write);
    check_one_commit(&lock);
    peer.try_edit().unwrap().discard();
    assert_eq!(clones.get(), 2);
    assert_eq!(lock.local.version(), 1);
}

#[test]
fn panicking_clone_and_callback_do_not_publish_or_disable_writes() {
    struct BadClone;
    impl Clone for BadClone {
        fn clone(&self) -> Self {
            panic!("bad clone")
        }
    }
    let lock = LfrLock::new(BadClone);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(lock.write()))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| drop(lock.edit()))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| lock.try_swap(BadClone))).is_err());
    assert!(
        catch_unwind(AssertUnwindSafe(
            || lock.fetch_and_update(|_| panic!("bad callback"))
        ))
        .is_err()
    );
    assert!(!lock.local.is_pinned());
    assert_eq!(lock.local.version(), 0);
    lock.store(BadClone);
    check_one_commit(&lock);
}

#[test]
fn unwind_auto_commits_but_does_not_commit_an_explicit_edit() {
    let lock = LfrLock::new(0);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let mut auto = lock.write();
            *auto = 11;
            panic!("unfinished");
        }))
        .is_err()
    );
    assert_eq!((lock.get(), lock.local.version()), (11, 1));
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let mut explicit = lock.try_edit().expect("not busy after panic");
            *explicit = 23;
            panic!("unfinished");
        }))
        .is_err()
    );
    assert_eq!((lock.get(), lock.local.version()), (11, 1));
    *lock.try_write().expect("not busy after another panic") = 42;
    assert_eq!((lock.get(), lock.local.version()), (42, 2));
}
