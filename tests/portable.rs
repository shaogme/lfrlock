#![cfg(not(swmr_loom))]

use lfrlock::{Accelerated, Backend, LfrLock, LfrLockFactory, Portable};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
};

#[test]
fn sharing_types_and_non_clone_local_values() {
    fn traits<B: Backend>() {
        fn movable<T: Send>() {}
        fn shareable<T: Send + Sync>() {}
        movable::<LfrLock<u32, B>>();
        shareable::<LfrLockFactory<u32, B>>();
    }
    traits::<Portable>();
    traits::<Accelerated>();

    #[derive(Debug)]
    struct Local(Rc<u32>);
    let lock = LfrLock::with_backend(Local(Rc::new(5)), Portable);
    let peer = lock.clone().factory().clone().create();
    let old = lock.read();
    peer.try_update(|n| Local(Rc::new(*n.0 + 1))).unwrap();
    assert_eq!(*old.0, 5);
    assert_eq!(*lock.filter(|v| *v.0 > 5).unwrap().0, 6);
    assert_eq!(peer.map(|v| *v.0), 6);
    assert!(format!("{lock:?}").contains("Local(6)"));
}

#[test]
fn nested_reads_refresh_the_pointer_but_do_not_move_the_outer_pin() {
    let factory = LfrLockFactory::new(1000);
    let lock = factory.create();
    let other_slot = lock.clone();
    let outer = lock.read();
    let old = lock.try_fetch_and_update(|n| n + 1).unwrap();
    let new = lock.try_update_and_fetch(|n| n + 1).unwrap();
    assert_eq!((*outer, *old, *new), (1000, 1000, 1002));
    assert_eq!(outer.version(), new.version());
    assert_eq!(other_slot.read().version(), 2);
    assert_eq!(factory.create().read().version(), 2);
    assert_eq!(lock.try_swap(99).unwrap(), 1002);
    assert_eq!(lock.get(), 99);
    assert_eq!((*outer, *old, *new), (1000, 1000, 1002));
}

#[test]
fn explicit_edits_hold_the_writer_but_do_not_publish_on_drop() {
    let lock = LfrLock::new(0);
    let other = lock.factory().create();
    {
        let mut edit = lock.edit();
        *edit = 10;
        assert_eq!(format!("{other:?}"), "LfrLock { data: 0 }");
        assert!(other.try_edit().is_none());
        assert!(other.try_write().is_none());
    }
    let mut edit = other.try_edit().unwrap();
    assert_eq!(*edit, 0);
    *edit = 20;
    edit.discard();
    assert_eq!(lock.get(), 0);
    let mut edit = lock.edit();
    *edit += 1;
    edit.commit().unwrap();
    assert_eq!(other.get(), 1);
}

#[test]
fn discarded_draft_is_dropped_after_unlocking() {
    #[derive(Clone)]
    struct Draft(Option<Rc<dyn Fn()>>);
    impl Drop for Draft {
        fn drop(&mut self) {
            if let Some(probe) = &self.0 {
                probe();
            }
        }
    }

    let lock = LfrLock::new(Draft(None));
    let peer = lock.clone();
    let checked = Rc::new(Cell::new(false));
    let flag = checked.clone();
    let mut edit = lock.edit();
    edit.0 = Some(Rc::new(move || {
        flag.set(peer.try_edit().is_some());
    }));
    edit.discard();
    assert!(checked.get());
}

#[test]
fn pinned_objects_are_not_dropped_early_and_every_object_is_dropped_once() {
    const N: usize = 12;
    struct CountDrop(usize, Arc<[AtomicUsize; N]>);
    impl Drop for CountDrop {
        fn drop(&mut self) {
            assert_eq!(self.1[self.0].fetch_add(1, Relaxed), 0);
        }
    }
    let counts = Arc::new([const { AtomicUsize::new(0) }; N]);
    {
        let lock = LfrLock::new(CountDrop(0, counts.clone()));
        let outer = lock.read();
        let guard = outer.clone();
        for i in 1..N {
            lock.store(CountDrop(i, counts.clone()));
        }
        let nested = lock.read();
        drop(outer);
        lock.collect();
        assert_eq!(guard.0, 0);
        assert_eq!(counts[0].load(Relaxed), 0);
        assert_eq!(nested.0, N - 1);
        drop(guard);
        drop(nested);
        lock.try_collect().unwrap();
        assert_eq!(counts[0].load(Relaxed), 1);
    }
    assert!(counts.iter().all(|n| n.load(Relaxed) == 1));
}

#[test]
fn another_writer_can_finish_while_either_output_is_pinned() {
    let lock = LfrLock::new(0);
    let factory = lock.factory();
    let old = lock.fetch_and_update(|v| v + 1);
    let new = lock.update_and_fetch(|v| v + 1);
    thread::spawn(move || {
        let peer = factory.create();
        peer.try_update(|v| v + 1).unwrap();
        peer.try_collect().unwrap();
    })
    .join()
    .unwrap();
    assert_eq!((*old, *new, lock.get()), (0, 2, 3));
}
