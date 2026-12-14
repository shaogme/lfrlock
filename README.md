# LfrLock: Lock-Free Read Lock

[![Crates.io](https://img.shields.io/crates/v/lfrlock)](https://crates.io/crates/lfrlock)
[![Documentation](https://docs.rs/lfrlock/badge.svg)](https://docs.rs/lfrlock)
[![License](https://img.shields.io/crates/l/lfrlock)](LICENSE-MIT)

A snapshot lock built on [smr-swap](https://docs.rs/smr-swap/0.11.0). A registered
handle pins the current value without taking the writer mutex, so readers can
keep using an older snapshot while writers publish newer values. Pinning may
retry; reader registration, reclamation, and user callbacks are not wait-free.

[中文文档](README_CN.md) | [English](README.md)

> **Note**: If you need a specialized Single-Writer Multiple-Reader (SWMR) version, please use [smr-swap](https://github.com/ShaoG-R/smr-swap) directly.

## Features

- **Snapshot reads**: `read`, `map`, `filter`, and `get` do not take the writer mutex.
- **Typed barrier backends**: `Portable` is the default; `Accelerated` probes for a supported OS barrier.
- **Serialized writes**: Writer operations use one mutex, selected with the `std`, `parking_lot`, or `spin` feature.
- **Two editing styles**: `WriteGuard` publishes on drop; `EditGuard` publishes only when `commit` is called.
- **Safe reclamation**: `smr-swap` keeps values alive for readers that still hold snapshots.

## No-std Support

`lfrlock` supports `no_std` environments. To use it in a `no_std` crate:

1. Disable default features.
2. Enable the `spin` feature if you need Mutex support (which `LfrLock` uses for writes).
3. Ensure `alloc` is available and the target supports pointer-width atomics.

```toml
[dependencies]
lfrlock = { version = "0.4", default-features = false, features = ["spin"] }
```

The mutex feature selects how writers are serialized. The barrier backend is a
separate choice: `Portable` works without an OS probe; `Accelerated` depends on
OS support and can report barrier failures.

- **`std`** (default): Uses `std::sync::Mutex`.
- **`parking_lot`**: Uses `parking_lot::Mutex` for potentially better performance in highly contended scenarios.
- **`spin`**: Uses `spin::Mutex`, primarily for `no_std` environments.

If multiple mutex features are enabled, the priority is: `parking_lot` > `std` > `spin`.

## Quick Start

### Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
lfrlock = "0.4"
```

### Basic Usage

```rust
use lfrlock::LfrLock;
use std::thread;

#[derive(Debug, Clone)]
struct Data {
    value: i32,
}

fn main() {
    // Create a new LfrLock
    let lock = LfrLock::new(Data { value: 0 });

    let lock_clone = lock.clone();
    let handle = thread::spawn(move || {
        // Pin a snapshot without taking the writer mutex.
        let data = lock_clone.read();
        println!("Reader sees: {}", data.value);
    });

    // Write data using WriteGuard (serialized)
    {
        let mut guard = lock.write();
        guard.value = 42;
    } // Auto-commit on drop

    handle.join().unwrap();
    
    let data = lock.read();
    println!("Final value: {}", data.value);
}
```

### Shared Access (Multi-threaded)

`LfrLock` is not `Sync`, because each handle owns a local reader slot. Use a
`LfrLockFactory` to create one handle per worker; the factory is `Clone` and,
when `T: Send + Sync`, `Send + Sync`. For `T: Send + Sync`, an `LfrLock` can
move between threads but cannot be shared concurrently. Cloning an `LfrLock`
also registers an independent reader slot and does not clone the stored value.

```rust
use lfrlock::LfrLock;
use std::sync::Arc;
use std::thread;

fn main() {
    // Create a lock in the main thread
    let lock = LfrLock::new(0);
    
    // Create a factory for sharing (Sync + Clone)
    let factory = lock.factory();
    let factory = Arc::new(factory);

    let mut handles = vec![];

    for i in 0..4 {
        let factory = factory.clone();
        handles.push(thread::spawn(move || {
            // Create a thread-local lock instance
            let lock = factory.create();
            let val = lock.read();
            println!("Thread {} sees: {}", i, *val);
        }));
    }

    // Main thread can still use 'lock'
    lock.store(1);

    for h in handles {
        h.join().unwrap();
    }
}
```

## API Overview

`LfrLock<T, B = Portable>` combines a local reader handle with access to the
shared writer. `B` is a concrete [`Backend`](https://docs.rs/swmr-barrier/0.2.2/swmr_barrier/trait.Backend.html)
type shared by every handle and writer for this lock.

### Creating a lock and selecting a backend

- **`LfrLock::new(initial)`** and **`LfrLockFactory::new(initial)`** use `Portable`.
- **`with_backend(initial, backend)`** constructs either type with a selected backend.
- **`try_new_accelerated(initial)`** probes the OS and constructs an accelerated lock or factory. On failure it drops `initial`; probe first with `Accelerated::try_init()` if you need to keep the value for a fallback.
- **`From<T>`** and **`Default`** construct a Portable `LfrLock`.
- **`clone()`** on a lock shares the writer and registers a separate reader. Cloning a factory only clones the factory; `create()` registers a reader.

`Accelerated::try_init()` can fail at startup. Its selected OS operation stays
fixed for the lifetime of the lock, and later writer-side barriers can also
fail. On Linux the default initialization may try a system-wide barrier if the
private barrier is unavailable. To prohibit that fallback, depend directly on
`swmr-barrier = "0.2.2"` and initialize with
`Accelerated::try_init_with(swmr_barrier::InitPolicy::ProcessOnly)`.

`Backend` is sealed: the supported choices are `Portable` and `Accelerated`.

```rust
use lfrlock::{Accelerated, Backend, LfrLockFactory, Portable};

struct Config(String);

fn serve<B: Backend>(factory: LfrLockFactory<Config, B>) -> String {
    let local = factory.create();
    local.read().0.clone()
}

let initial = Config(String::from("ready"));
let result = match Accelerated::try_init() {
    Ok(backend) => serve(LfrLockFactory::with_backend(initial, backend)),
    Err(reason) => {
        eprintln!("using Portable: {reason}");
        serve(LfrLockFactory::with_backend(initial, Portable))
    }
};
assert_eq!(result, "ready");
```

The old `const RP: bool` type parameter is replaced by `B: Backend`. Migrate
`false` to `Portable` and `true` (including `new_read_preferred`) to an explicit
`Accelerated` initialization attempt. These backends choose a **barrier pair**;
they do not set writer fairness or promise a read/write scheduling policy.

### Read operations

- **`read() -> ReadGuard<T, B>`**: Pins a snapshot without taking the writer mutex. A nested read may see a newer object while an outer guard remains pinned to an older one.
- **`map(f)`** and **`filter(f)`**: Project a pinned snapshot or return a guard only when the predicate matches.
- **`get() -> T`**: Clones the current snapshot; requires `T: Clone`.
- **`ReadGuard::version()`**: Reports its protection version, not an application revision number. A nested read can have the same protection lower bound as an outer pin while pointing to a newer value.

These read methods are available with both backends. `ReadGuard` is local to its
originating thread and should be dropped when access to the snapshot is done.

### Write and update operations

- Both backends provide **`try_store`**, **`try_update`**, **`try_swap`**, **`try_update_and_fetch`**, **`try_fetch_and_update`**, and **`try_collect`**. The `try_` write methods can report barrier or reclamation failures; they still wait for the writer mutex.
- `swap` and `try_swap` require `T: Clone` and return a clone of the previous value. Update closures have the form `FnOnce(&T) -> T`, run once under the writer mutex, and panic before publication if they panic.
- `try_update_and_fetch` returns a guard to the exact new publication. `try_fetch_and_update` returns a guard to the exact input snapshot passed to the closure. Pinning and publication happen under the same writer mutex, but the returned guard does not hold that mutex.
- Portable also provides infallible **`store`**, **`swap`**, **`update`**, **`update_and_fetch`**, **`fetch_and_update`**, and **`collect`**.
- **`try_write()`** and **`try_edit()`** are different: they try to acquire the writer mutex and return `None` if it is busy. The ordinary `write()` and `edit()` methods wait for it.

### Editing guards

- **`WriteGuard<T>`** is Portable-only and requires `T: Clone`. It clones the current value under the writer mutex and publishes the draft on drop, even if it was not modified or the thread is unwinding.
- **`EditGuard<T, B>`** works with either backend and requires `T: Clone`. It holds the writer mutex while editing a clone. `commit()` publishes once; `discard()` or dropping the guard releases the draft without publishing it. A failed `commit()` still means the draft was published.
- Both guards are `!Send + !Sync`. Do not hold them across `.await`, re-enter a writer while holding one, or re-enter from a callback or destructor that runs while the writer mutex is held.

### Errors after publication

An error from a `try_` write operation can mean the new value is already
published and only automatic reclamation failed. Never replay the write or its
closure. `CommittedError<R>::into_parts()` recovers both the `BarrierError` and
the original result (a clone or a read guard); `error()` inspects the barrier
error without consuming the result. Release any returned guard, then retry
collection with `try_collect()`.

| Operation | Error result | State on error |
| --- | --- | --- |
| `try_store`, `try_update`, `EditGuard::commit` | `BarrierError` | Published; automatic reclamation failed. |
| `try_swap` | `CommittedError<T>` | Published; the error owns the old value clone. |
| `try_update_and_fetch` | `CommittedError<ReadGuard<…>>` | Published; the error owns a guard to the new value. |
| `try_fetch_and_update` | `CommittedError<ReadGuard<…>>` | Published; the error owns a guard to the old value. |
| `try_collect` | `BarrierError` | Nothing published; safe to retry. |

```rust
use lfrlock::{Backend, LfrLock};

fn increment<B: Backend>(lock: &LfrLock<u64, B>) -> u64 {
    match lock.try_update_and_fetch(|value| value + 1) {
        Ok(new) => *new,
        Err(committed) => {
            let (error, new) = committed.into_parts();
            let value = *new;
            drop(new);
            eprintln!("published {value}; collection failed: {error}");
            if let Err(retry) = lock.try_collect() {
                eprintln!("collection still failed: {retry}");
            }
            value
        }
    }
}

assert_eq!(increment(&LfrLock::new(4_u64)), 5);
```

## Implementation Details

`LfrLock` uses `smr-swap` for versioned snapshots and safe reclamation. A mutex
serializes writers; each registered reader pins a snapshot without acquiring
that mutex. The backend supplies the paired reader and writer barriers used by
the reclamation protocol.

## Performance Characteristics

These are local measurements of the v0.4.0 benchmark suite, run on 2026-12-14.
They replace the previous v0.3.1 measurements and are not a cross-version
comparison.

Environment: AMD Ryzen 9 7950X, 16 cores / 32 threads, x86_64 Linux
7.3.8-xanmod1, Rust 1.100.1. CPUs 0–31 were available to the process; CPU
frequency boost was disabled. `Accelerated::try_init()` selected
`LinuxPrivateExpedited`.

Command: `cargo bench --locked --bench lock_benchmark -- --sample-size 10 --warm-up-time 0.5 --measurement-time 1`.
Values are Criterion time estimates. Single-operation rows are ns/op;
concurrent rows are the time for one complete benchmark iteration, including
lock setup, thread creation and joins. Read-heavy labels use four readers,
10,000 reads per reader, and one writer with `10,000 / N` writes for `1:N`;
write-heavy rows use four writers and 1,000 operations per worker. Backend
probing is performed once before timing. The short sampling period and
scheduler activity make concurrent results approximate.

### Benchmark Summary

| Scenario | LfrLock (Portable) | LfrLock (Accelerated) | ArcSwap | Mutex |
| ---------- | ------------------: | --------------------: | ------: | ----: |
| **Read only (single thread)** | 2.06 ns | **1.57 ns** | 2.91 ns | 2.82 ns |
| **Read heavy (concurrent)** (1:1000) | 83.18 µs | **82.63 µs** | 108.44 µs | 1.14 ms |
| **Read heavy (concurrent)** (1:100) | **91.03 µs** | 117.55 µs | 138.06 µs | 1.08 ms |
| **Read heavy (concurrent)** (1:10) | **155.44 µs** | 303.73 µs | 401.84 µs | 1.43 ms |
| **Write heavy (concurrent)** (16R:4W) | 760.92 µs | 2.33 ms | 2.87 ms | **440.92 µs** |
| **Write heavy (concurrent)** (8R:4W) | 668.83 µs | 2.03 ms | 3.36 ms | **247.10 µs** |
| **Write heavy (concurrent)** (4R:4W) | 594.58 µs | 1.99 ms | 3.58 ms | **163.62 µs** |
| **Creation (`new`)** | 78.67 ns | 80.40 ns | 484.46 ns | **5.83 ns** |
| **Handle clone** | 35.86 ns | 46.99 ns | **2.47 ns** | 2.50 ns |

The read and write rows above use the default Portable backend. The additional
backend microbenchmarks use a `u64` payload and isolate registered reads,
factory registration, store, and edit/commit:

| Operation | Portable | Accelerated (`LinuxPrivateExpedited`) |
| --- | ---: | ---: |
| Registered read | 1.44 ns | **1.20 ns** |
| Factory create | **20.03 ns** | 60.00 ns |
| Store | **10.20 ns** | 147.99 ns |
| Edit and commit | **10.67 ns** | 181.93 ns |

### Analysis

- Accelerated had the lowest single-thread read point estimate. At 1:1000 its concurrent read-heavy result was nearly tied with Portable; at 1:100 and 1:10, Portable was faster. Both backends beat ArcSwap and Mutex in all three read-heavy batches.
- Mutex was fastest in every write-heavy batch. Portable came next, while Accelerated took 1.99–2.33 ms per batch; this shows the writer-side OS barrier cost under repeated publication and collection.
- In the isolated backend tests, Accelerated registered reads measured 1.20 ns versus 1.44 ns for Portable. Factory creation measured 60.00 ns versus 20.03 ns, and store/edit-commit measured about 15–17 times more. Register a reader once per worker; choose Accelerated when its read benefit justifies the added registration and writer cost.
- LfrLock cloning registers a new local reader; ArcSwap and Mutex clone an `Arc`, so those clone rows measure different work. Lock construction excludes backend probing.
- Bold marks the lowest point estimate in each row. A `black_box` barrier keeps measured reads and created/cloned handles observable to the optimizer. These short local runs are descriptive measurements, not performance guarantees; repeat on the target machine and workload before choosing a backend.

## License

This project is licensed under either of

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.
