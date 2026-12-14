use arc_swap::ArcSwap;
use criterion::{Criterion, criterion_group};
use lfrlock::{Accelerated, Backend, LfrLock, Portable};
use std::hint::black_box;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

#[derive(Clone)]
struct Data(Vec<u32>);

// Benchmark every LfrLock workload with the same initialized backends. Keep
// probe time outside the measured operations.
static ACCELERATED: OnceLock<Option<Accelerated>> = OnceLock::new();

fn accelerated_backend() -> Option<Accelerated> {
    *ACCELERATED.get_or_init(|| match Accelerated::try_init() {
        Ok(backend) => {
            eprintln!("Accelerated backend: {:?}", backend.kind());
            Some(backend)
        }
        Err(reason) => {
            eprintln!("Accelerated backend unavailable: {reason}");
            None
        }
    })
}

// Keep measured reads and constructed/cloned values observable to the optimizer.

// 1. Single-thread reads.
fn read_only_single_thread(c: &mut Criterion) {
    let mut group = c.benchmark_group("read_only_single_thread");

    let portable = LfrLock::new(Data(vec![0; 10]));
    group.bench_function("LfrLock/Portable", |b| {
        b.iter(|| black_box(portable.read().0[0]))
    });

    if let Some(backend) = accelerated_backend() {
        let accelerated = LfrLock::with_backend(Data(vec![0; 10]), backend);
        group.bench_function("LfrLock/Accelerated", |b| {
            b.iter(|| black_box(accelerated.read().0[0]))
        });
    }

    let lock = ArcSwap::from_pointee(Data(vec![0; 10]));
    group.bench_function("ArcSwap", |b| b.iter(|| black_box(lock.load().0[0])));

    let lock = Mutex::new(Data(vec![0; 10]));
    group.bench_function("Mutex", |b| b.iter(|| black_box(lock.lock().unwrap().0[0])));
    group.finish();
}

// 2. Four readers and one writer. Each reader performs 10,000 reads; the
// writer performs 10,000 / N stores for the displayed 1:N ratio.
fn bench_lfrlock_read_heavy<B: Backend + Copy + 'static>(
    c: &mut Criterion,
    backend_name: &str,
    backend: B,
) {
    let mut group = c.benchmark_group(format!("read_heavy_concurrent/LfrLock/{backend_name}"));
    group.sample_size(10);
    let num_readers = 4;
    let ops_per_thread = 10_000;

    for write_ratio in [1000, 100, 10] {
        let ratio = format!("1:{write_ratio}");
        let num_writes = ops_per_thread / write_ratio;
        group.bench_function(&ratio, |b| {
            b.iter(|| {
                let lock = LfrLock::with_backend(Data(vec![0; 10]), backend);
                let mut handles = Vec::with_capacity(num_readers + 1);

                for _ in 0..num_readers {
                    let local = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            black_box(local.read().0[0]);
                        }
                    }));
                }

                let writer = lock.clone();
                handles.push(thread::spawn(move || {
                    for _ in 0..num_writes {
                        writer.try_store(Data(vec![0; 10])).unwrap();
                    }
                }));

                for handle in handles {
                    handle.join().unwrap();
                }
            })
        });
    }
    group.finish();
}

fn read_heavy_concurrent(c: &mut Criterion) {
    bench_lfrlock_read_heavy(c, "Portable", Portable);
    if let Some(backend) = accelerated_backend() {
        bench_lfrlock_read_heavy(c, "Accelerated", backend);
    }

    let mut group = c.benchmark_group("read_heavy_concurrent");
    group.sample_size(10);
    let num_readers = 4;
    let ops_per_thread = 10_000;

    for write_ratio in [1000, 100, 10] {
        let ratio = format!("1:{write_ratio}");
        let num_writes = ops_per_thread / write_ratio;

        group.bench_function(format!("ArcSwap/{ratio}"), |b| {
            b.iter(|| {
                let lock = Arc::new(ArcSwap::from_pointee(Data(vec![0; 10])));
                let mut handles = Vec::with_capacity(num_readers + 1);
                for _ in 0..num_readers {
                    let reader = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            black_box(reader.load().0[0]);
                        }
                    }));
                }
                let writer = lock.clone();
                handles.push(thread::spawn(move || {
                    for _ in 0..num_writes {
                        writer.store(Arc::new(Data(vec![0; 10])));
                    }
                }));
                for handle in handles {
                    handle.join().unwrap();
                }
            })
        });

        group.bench_function(format!("Mutex/{ratio}"), |b| {
            b.iter(|| {
                let lock = Arc::new(Mutex::new(Data(vec![0; 10])));
                let mut handles = Vec::with_capacity(num_readers + 1);
                for _ in 0..num_readers {
                    let reader = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            black_box(reader.lock().unwrap().0[0]);
                        }
                    }));
                }
                let writer = lock.clone();
                handles.push(thread::spawn(move || {
                    for _ in 0..num_writes {
                        *writer.lock().unwrap() = Data(vec![0; 10]);
                    }
                }));
                for handle in handles {
                    handle.join().unwrap();
                }
            })
        });
    }
    group.finish();
}

// 3. Four writers and 16, 8, or 4 readers; each worker performs 1,000 ops.
fn bench_lfrlock_write_heavy<B: Backend + Copy + 'static>(
    c: &mut Criterion,
    backend_name: &str,
    backend: B,
) {
    let mut group = c.benchmark_group(format!("write_heavy_concurrent/LfrLock/{backend_name}"));
    group.sample_size(10);
    let num_writers = 4;
    let ops_per_thread = 1_000;

    for num_readers in [16, 8, 4] {
        let config = format!("{num_readers}R:{num_writers}W");
        group.bench_function(&config, |b| {
            b.iter(|| {
                let lock = LfrLock::with_backend(Data(vec![0; 10]), backend);
                let mut handles = Vec::with_capacity(num_readers + num_writers);

                for _ in 0..num_readers {
                    let reader = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            black_box(reader.read().0[0]);
                        }
                    }));
                }
                for _ in 0..num_writers {
                    let writer = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            writer.try_store(Data(vec![0; 10])).unwrap();
                        }
                    }));
                }
                for handle in handles {
                    handle.join().unwrap();
                }
            })
        });
    }
    group.finish();
}

fn write_heavy_concurrent(c: &mut Criterion) {
    bench_lfrlock_write_heavy(c, "Portable", Portable);
    if let Some(backend) = accelerated_backend() {
        bench_lfrlock_write_heavy(c, "Accelerated", backend);
    }

    let mut group = c.benchmark_group("write_heavy_concurrent");
    group.sample_size(10);
    let num_writers = 4;
    let ops_per_thread = 1_000;

    for num_readers in [16, 8, 4] {
        let config = format!("{num_readers}R:{num_writers}W");

        group.bench_function(format!("ArcSwap/{config}"), |b| {
            b.iter(|| {
                let lock = Arc::new(ArcSwap::from_pointee(Data(vec![0; 10])));
                let mut handles = Vec::with_capacity(num_readers + num_writers);
                for _ in 0..num_readers {
                    let reader = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            black_box(reader.load().0[0]);
                        }
                    }));
                }
                for _ in 0..num_writers {
                    let writer = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            writer.store(Arc::new(Data(vec![0; 10])));
                        }
                    }));
                }
                for handle in handles {
                    handle.join().unwrap();
                }
            })
        });

        group.bench_function(format!("Mutex/{config}"), |b| {
            b.iter(|| {
                let lock = Arc::new(Mutex::new(Data(vec![0; 10])));
                let mut handles = Vec::with_capacity(num_readers + num_writers);
                for _ in 0..num_readers {
                    let reader = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            black_box(reader.lock().unwrap().0[0]);
                        }
                    }));
                }
                for _ in 0..num_writers {
                    let writer = lock.clone();
                    handles.push(thread::spawn(move || {
                        for _ in 0..ops_per_thread {
                            *writer.lock().unwrap() = Data(vec![0; 10]);
                        }
                    }));
                }
                for handle in handles {
                    handle.join().unwrap();
                }
            })
        });
    }
    group.finish();
}

// 4. Creation and handle cloning. Backend probing stays outside the timed loop.
fn bench_creation_and_cloning(c: &mut Criterion) {
    let mut group = c.benchmark_group("creation_and_cloning");

    group.bench_function("new/LfrLock/Portable", |b| {
        b.iter(|| drop(black_box(LfrLock::new(Data(vec![0; 10])))))
    });
    if let Some(backend) = accelerated_backend() {
        group.bench_function("new/LfrLock/Accelerated", |b| {
            b.iter(|| drop(black_box(LfrLock::with_backend(Data(vec![0; 10]), backend))))
        });
    }
    group.bench_function("new/ArcSwap", |b| {
        b.iter(|| drop(black_box(ArcSwap::from_pointee(Data(vec![0; 10])))))
    });
    group.bench_function("new/Mutex", |b| {
        b.iter(|| drop(black_box(Mutex::new(Data(vec![0; 10])))))
    });

    let portable = LfrLock::new(Data(vec![0; 10]));
    group.bench_function("clone/LfrLock/Portable", |b| {
        b.iter(|| drop(black_box(portable.clone())))
    });
    if let Some(backend) = accelerated_backend() {
        let accelerated = LfrLock::with_backend(Data(vec![0; 10]), backend);
        group.bench_function("clone/LfrLock/Accelerated", |b| {
            b.iter(|| drop(black_box(accelerated.clone())))
        });
    }
    let arc_swap = Arc::new(ArcSwap::from_pointee(Data(vec![0; 10])));
    group.bench_function("clone/ArcSwap", |b| {
        b.iter(|| drop(black_box(arc_swap.clone())))
    });
    let mutex = Arc::new(Mutex::new(Data(vec![0; 10])));
    group.bench_function("clone/Mutex", |b| b.iter(|| drop(black_box(mutex.clone()))));
    group.finish();
}

// These isolated operations make the backend's registration and writer costs
// visible alongside the end-to-end concurrent comparisons.
fn typed_backends(c: &mut Criterion) {
    fn measure<B: Backend>(c: &mut Criterion, name: &str, backend: B) {
        let lock = LfrLock::with_backend(0_u64, backend);
        let factory = lock.factory();
        let mut group = c.benchmark_group(name);
        group.bench_function("registered_read", |b| b.iter(|| black_box(*lock.read())));
        group.bench_function("factory_create", |b| {
            b.iter(|| drop(black_box(factory.create())))
        });
        group.bench_function("store", |b| {
            b.iter(|| lock.try_store(black_box(1)).unwrap())
        });
        group.bench_function("edit_commit", |b| {
            b.iter(|| {
                let mut edit = lock.edit();
                *edit = edit.wrapping_add(1);
                edit.commit().unwrap();
            })
        });
        group.finish();
    }

    measure(c, "portable", Portable);
    if let Some(backend) = accelerated_backend() {
        measure(c, &format!("accelerated/{:?}", backend.kind()), backend);
    }
}

criterion_group!(
    benches,
    typed_backends,
    read_only_single_thread,
    read_heavy_concurrent,
    write_heavy_concurrent,
    bench_creation_and_cloning
);

fn main() {
    // Never run a native benchmark outside a Loom model with modeled primitives.
    if !cfg!(swmr_loom) {
        benches();
        Criterion::default().configure_from_args().final_summary();
    }
}
