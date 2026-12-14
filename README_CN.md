# LfrLock: 无锁读取锁 (Lock-Free Read Lock)

[![Crates.io](https://img.shields.io/crates/v/lfrlock)](https://crates.io/crates/lfrlock)
[![Documentation](https://docs.rs/lfrlock/badge.svg)](https://docs.rs/lfrlock)
[![License](https://img.shields.io/crates/l/lfrlock)](LICENSE-MIT)

基于 [smr-swap](https://docs.rs/smr-swap/0.11.0) 的快照锁。已注册的句柄无需获取写入互斥锁即可固定当前值，因此读者可以继续使用旧快照，同时写入者发布新值。固定快照时可能重试；读者注册、回收和用户回调都不是无等待操作。

[中文文档](README_CN.md) | [English](README.md)

> **注意**：若需要 SWMR (单写多读) 特化版本，请直接使用 [smr-swap](https://github.com/ShaoG-R/smr-swap)。

## 特性

- **快照读取**：`read`、`map`、`filter` 和 `get` 不获取写入互斥锁。
- **类型化屏障后端**：默认使用 `Portable`；`Accelerated` 会探测受支持的操作系统屏障。
- **写入串行化**：写操作使用一个互斥锁，可通过 `std`、`parking_lot` 或 `spin` 特性选择。
- **两种编辑方式**：`WriteGuard` 在 drop 时发布；`EditGuard` 仅在调用 `commit` 时发布。
- **安全回收**：`smr-swap` 会在读者仍持有快照时保留相应的值。

## No-std 支持

`lfrlock` 支持 `no_std` 环境。要在 `no_std` crate 中使用它：

1. 禁用默认特性。
2. 如果需要 Mutex 支持（`LfrLock` 用于写入），请启用 `spin` 特性。
3. 确保 `alloc` 可用，且目标支持指针宽度的原子操作。

```toml
[dependencies]
lfrlock = { version = "0.4", default-features = false, features = ["spin"] }
```

互斥锁特性用于选择写入串行化方式。屏障后端是另一项独立选择：`Portable` 无需探测操作系统；`Accelerated` 取决于操作系统支持，且可能报告屏障故障。

- **`std`** (默认): 使用 `std::sync::Mutex`。
- **`parking_lot`**: 使用 `parking_lot::Mutex` 以在高度竞争场景下获得更好的性能。
- **`spin`**: 使用 `spin::Mutex`, 主要用于 `no_std` 环境。

如果同时启用了多个互斥锁特性，优先级为：`parking_lot` > `std` > `spin`。

## 快速开始

### 安装

在你的 `Cargo.toml` 中添加：

```toml
[dependencies]
lfrlock = "0.4"
```

### 基本用法

```rust
use lfrlock::LfrLock;
use std::thread;

#[derive(Debug, Clone)]
struct Data {
    value: i32,
}

fn main() {
    // 创建一个新的 LfrLock
    let lock = LfrLock::new(Data { value: 0 });

    let lock_clone = lock.clone();
    let handle = thread::spawn(move || {
        // 固定快照，不获取写入互斥锁。
        let data = lock_clone.read();
        println!("Reader sees: {}", data.value);
    });

    // 使用 WriteGuard 写入数据（串行化）
    {
        let mut guard = lock.write();
        guard.value = 42;
    } // drop 时自动提交

    handle.join().unwrap();
    
    let data = lock.read();
    println!("Final value: {}", data.value);
}
```

### 共享访问 (多线程)

`LfrLock` 不是 `Sync`，因为每个句柄都拥有本地读者槽。可使用 `LfrLockFactory` 为每个工作线程创建一个句柄；工厂可 `Clone`，且当 `T: Send + Sync` 时也实现 `Send + Sync`。对于 `T: Send + Sync`，`LfrLock` 可以在线程间移动，但不能被多个线程同时共享。克隆 `LfrLock` 同样会注册独立读者槽，但不会克隆存储值。

```rust
use lfrlock::LfrLock;
use std::sync::Arc;
use std::thread;

fn main() {
    // 在主线程创建锁
    let lock = LfrLock::new(0);
    
    // 创建用于共享的工厂 (Sync + Clone)
    let factory = lock.factory();
    let factory = Arc::new(factory);

    let mut handles = vec![];

    for i in 0..4 {
        let factory = factory.clone();
        handles.push(thread::spawn(move || {
            // 创建线程本地的锁实例
            let lock = factory.create();
            let val = lock.read();
            println!("Thread {} sees: {}", i, *val);
        }));
    }

    // 主线程仍然可以使用 'lock'
    lock.store(1);

    for h in handles {
        h.join().unwrap();
    }
}
```

## API 概览

`LfrLock<T, B = Portable>` 将本地读者句柄与共享写入访问组合在一起。`B` 是此锁的写入者及所有读者共同使用的具体 [`Backend`](https://docs.rs/swmr-barrier/0.2.2/swmr_barrier/trait.Backend.html) 类型。

### 创建锁并选择后端

- **`LfrLock::new(initial)`** 和 **`LfrLockFactory::new(initial)`** 使用 `Portable`。
- **`with_backend(initial, backend)`** 使用指定后端创建上述任一类型。
- **`try_new_accelerated(initial)`** 探测操作系统并创建加速锁或工厂。失败时会丢弃 `initial`；若需保留它以便回退，先调用 `Accelerated::try_init()`。
- **`From<T>`** 和 **`Default`** 创建 Portable `LfrLock`。
- 对锁调用 **`clone()`** 会共享写入者并注册另一个读者。克隆工厂只会克隆工厂；调用 `create()` 才会注册读者。

`Accelerated::try_init()` 可能在启动时失败。锁的操作系统后端在整个生命周期内固定，之后的写入侧屏障也可能失败。在 Linux 上，默认初始化在私有屏障不可用时可能尝试全系统屏障。若要禁止此回退，直接依赖 `swmr-barrier = "0.2.2"`，并使用 `Accelerated::try_init_with(swmr_barrier::InitPolicy::ProcessOnly)` 初始化。

`Backend` 是封闭 trait：当前支持 `Portable` 和 `Accelerated` 两种选择。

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
        eprintln!("改用 Portable：{reason}");
        serve(LfrLockFactory::with_backend(initial, Portable))
    }
};
assert_eq!(result, "ready");
```

旧版 `const RP: bool` 类型参数现由 `B: Backend` 取代。迁移时将 `false` 改为 `Portable`，将 `true`（包括 `new_read_preferred`）改为显式尝试初始化 `Accelerated`。这些后端选择的是一对**配对屏障**，不设置写入公平性，也不承诺读写调度策略。

### 读取操作

- **`read() -> ReadGuard<T, B>`**：无需获取写入互斥锁即可固定快照。嵌套读取可能看到较新的对象，而外层守卫仍固定在旧对象上。
- **`map(f)`** 和 **`filter(f)`**：投影固定的快照，或仅在谓词匹配时返回守卫。
- **`get() -> T`**：克隆当前快照；需要 `T: Clone`。
- **`ReadGuard::version()`**：报告保护版本，不是应用的修订号。嵌套读取指向较新值时，其保护下界仍可能与外层 pin 相同。

两种后端都支持这些读取方法。`ReadGuard` 仅能留在创建它的线程中；结束访问快照后应释放它。

### 写入与更新操作

- 两种后端均提供 **`try_store`**、**`try_update`**、**`try_swap`**、**`try_update_and_fetch`**、**`try_fetch_and_update`** 和 **`try_collect`**。带 `try_` 前缀的写操作可能报告屏障或回收故障；它们仍会等待写入互斥锁。
- `swap` 和 `try_swap` 需要 `T: Clone`，并返回旧值的克隆。更新闭包类型为 `FnOnce(&T) -> T`，在写入互斥锁内执行一次；若闭包 panic，则不会发布。
- `try_update_and_fetch` 返回指向本次确切发布值的守卫。`try_fetch_and_update` 返回指向传入闭包的确切输入快照的守卫。固定快照与发布在同一写入互斥锁内完成，但返回的守卫不持有该互斥锁。
- Portable 还提供不会返回错误的 **`store`**、**`swap`**、**`update`**、**`update_and_fetch`**、**`fetch_and_update`** 和 **`collect`**。
- **`try_write()`** 和 **`try_edit()`** 不同：它们尝试获取写入互斥锁，若锁正忙则返回 `None`。普通的 `write()` 和 `edit()` 会等待互斥锁。

### 编辑守卫

- **`WriteGuard<T>`** 仅适用于 Portable，且需要 `T: Clone`。它在写入互斥锁内克隆当前值，并在 drop 时发布草稿，即使草稿未修改或线程正在展开 panic 也会发布。
- **`EditGuard<T, B>`** 适用于两种后端，且需要 `T: Clone`。它在编辑副本期间持有写入互斥锁。只有 `commit()` 才会发布；调用 `discard()` 或直接 drop 会释放草稿而不发布。即使 `commit()` 返回错误，草稿也已经发布。
- 两种守卫都是 `!Send + !Sync`。不要跨 `.await` 持有守卫，不要持有守卫时重入写入，也不要从在写入互斥锁持有期间运行的回调或析构函数中重入。

### 发布后的错误

`try_` 写操作返回错误时，新值可能已经发布，只是自动回收失败。切勿重放写入或闭包。`CommittedError<R>::into_parts()` 可取回 `BarrierError` 和原始结果（克隆值或读守卫）；`error()` 可在不消费结果的情况下查看屏障错误。先释放返回的守卫，再用 `try_collect()` 重试回收。

| 操作 | 错误结果 | 出错时状态 |
| --- | --- | --- |
| `try_store`、`try_update`、`EditGuard::commit` | `BarrierError` | 已发布；自动回收失败。 |
| `try_swap` | `CommittedError<T>` | 已发布；错误对象持有旧值的克隆。 |
| `try_update_and_fetch` | `CommittedError<ReadGuard<…>>` | 已发布；错误对象持有指向新值的守卫。 |
| `try_fetch_and_update` | `CommittedError<ReadGuard<…>>` | 已发布；错误对象持有指向旧值的守卫。 |
| `try_collect` | `BarrierError` | 未发布；可以安全重试。 |

```rust
use lfrlock::{Backend, LfrLock};

fn increment<B: Backend>(lock: &LfrLock<u64, B>) -> u64 {
    match lock.try_update_and_fetch(|value| value + 1) {
        Ok(new) => *new,
        Err(committed) => {
            let (error, new) = committed.into_parts();
            let value = *new;
            drop(new);
            eprintln!("已发布 {value}，但回收失败：{error}");
            if let Err(retry) = lock.try_collect() {
                eprintln!("回收仍失败：{retry}");
            }
            value
        }
    }
}

assert_eq!(increment(&LfrLock::new(4_u64)), 5);
```

## 实现细节

`LfrLock` 使用 `smr-swap` 管理版本化快照并安全回收。互斥锁用于串行化写入；每个已注册读者都能在不获取该互斥锁的情况下固定快照。后端提供回收协议中配对的读侧和写侧屏障。

## 性能特性

以下是 2026-12-14 在本机运行的 v0.4.0 基准结果，替换了原有 v0.3.1 数据；它们不是跨版本对比。

环境：AMD Ryzen 9 7950X，16 核 / 32 线程，x86_64 Linux 7.3.8-xanmod1，Rust 1.100.1。进程可使用 CPU 0–31；CPU 频率提升已关闭。`Accelerated::try_init()` 选择了 `LinuxPrivateExpedited`。

命令：`cargo bench --locked --bench lock_benchmark -- --sample-size 10 --warm-up-time 0.5 --measurement-time 1`。数值为 Criterion 时间估计。单次操作行的单位是 ns/op；并发测试行是一次完整迭代的耗时，包含锁初始化、线程创建和 join。读密集标签使用 4 个读线程、每个读线程 10,000 次读取，以及一个写线程；`1:N` 时写线程执行 `10,000 / N` 次写入。写密集测试使用 4 个写线程，每个工作线程执行 1,000 次操作。后端探测只执行一次，且不计入测量。采样时间较短，调度也会影响并发结果，因此这些数据仅供参考。

### 基准测试摘要

| 场景 | LfrLock (Portable) | LfrLock (Accelerated) | ArcSwap | Mutex |
| ---------- | ----------------: | --------------------: | ------: | ----: |
| **只读 (单线程)** | 2.06 ns | **1.57 ns** | 2.91 ns | 2.82 ns |
| **读密集 (并发)** (1:1000) | 83.18 µs | **82.63 µs** | 108.44 µs | 1.14 ms |
| **读密集 (并发)** (1:100) | **91.03 µs** | 117.55 µs | 138.06 µs | 1.08 ms |
| **读密集 (并发)** (1:10) | **155.44 µs** | 303.73 µs | 401.84 µs | 1.43 ms |
| **写密集 (并发)** (16R:4W) | 760.92 µs | 2.33 ms | 2.87 ms | **440.92 µs** |
| **写密集 (并发)** (8R:4W) | 668.83 µs | 2.03 ms | 3.36 ms | **247.10 µs** |
| **写密集 (并发)** (4R:4W) | 594.58 µs | 1.99 ms | 3.58 ms | **163.62 µs** |
| **创建 (`new`)** | 78.67 ns | 80.40 ns | 484.46 ns | **5.83 ns** |
| **句柄克隆** | 35.86 ns | 46.99 ns | **2.47 ns** | 2.50 ns |

上表的读取和写入使用默认的 Portable 后端。以下后端微基准使用 `u64`，单独测量已注册读取、工厂注册、store 和 edit/commit：

| 操作 | Portable | Accelerated (`LinuxPrivateExpedited`) |
| --- | ---: | ---: |
| 已注册读取 | 1.44 ns | **1.20 ns** |
| 创建工厂句柄 | **20.03 ns** | 60.00 ns |
| Store | **10.20 ns** | 147.99 ns |
| 编辑并提交 | **10.67 ns** | 181.93 ns |

### 分析

- Accelerated 的单线程读取点估值最低。1:1000 并发读密集结果与 Portable 几乎持平；在 1:100 和 1:10 下，Portable 更快。两个后端在三组读密集测试中都快于 ArcSwap 和 Mutex。
- Mutex 在每组写密集测试中都最快。其次是 Portable；Accelerated 每批耗时为 1.99–2.33 ms，体现重复发布与回收时写侧操作系统屏障的成本。
- 后端微基准中，Accelerated 已注册读取为 1.20 ns，Portable 为 1.44 ns。工厂创建分别为 60.00 ns 和 20.03 ns；store 与 edit/commit 则慢约 15–17 倍。每个工作线程注册一次读者即可；只有读取收益足以抵消额外注册和写入成本时才选用 Accelerated。
- LfrLock 克隆会注册新的本地读者；ArcSwap 和 Mutex 克隆的是 `Arc`，因此这些克隆行测量的工作不同。锁创建测试不包含后端探测。
- 粗体标记每行点估值最低的数据。基准通过 `black_box` 确保读取结果及构造、克隆的句柄不会被优化器消除。本次短时本机数据仅用于观察趋势，不是性能保证；应在目标机器和实际负载下重复测量，再选择后端。

## 许可证

本项目采用以下任一许可证授权：

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

由你选择。
