---
name: rust-best-practices
description: >-
  Use when writing, reviewing, or optimizing performance-sensitive, concurrent,
  filesystem I/O, FFI, or unsafe Rust code in kylver-de.
---

# Systems-Rust Best Practices (`kylver-de`)

Tailored to `kylver-de`'s 64-bit Linux stack (Wayland/Smithay, Vulkan `ash`,
`wgpu`, Rune UI, PipeWire portal, `zbus`, and Luau host).

**Balance with Code Health 10.0:** Apply these rules to hot loops (render,
reconciler, input, IPC), cross-crate boundaries, concurrency, filesystem I/O,
and `unsafe` boundaries. Do not add micro-optimization boilerplate (extra
wrapper splits, boxed trivial errors, manual lookup tables) to cold glue code when it
hurts readability or CodeScene Code Health — let CodeScene guide structural
complexity.

## 1. Concurrency & Lock Discipline

- **Lift locks out of control-flow headers:** Never hold `.lock()`, `.read()`, or
  `.write()` guards inside `if let`, `while let`, or `match` scrutinees—the
  guard stays locked across the body/arms and can self-deadlock on re-entrant
  callbacks. Extract into a standalone `let taken = ...;` statement first so the
  guard drops at `;`.
- **Drop heavy data outside locks:** Swap collections in O(1) and drop retired
  state after unlocking (`let retired = std::mem::replace(&mut *guard, next);
  drop(guard); drop(retired);`). Keep allocations and file/process I/O outside
  critical sections.
- **Right primitive for the job:** Prefer `Atomic*` (or single-thread
  `Cell`/`RefCell`) over `RwLock` for single-word flags. Use OS-parked
  `std::sync::Mutex` in general code (never userspace spinlocks). Always guard
  `Condvar::wait` with `wait_while` / `while !ready`. Never hold locks or
  `RefCell` borrows across `.await`.

## 2. Hot-Path Allocations & Frame Loops

- **Reuse workhorse buffers:** In compositor/shell frame loops, prefer
  `dst.clone_from(src)` / `src.clone_into(&mut dst)` or `std::mem::swap` with a
  scratch buffer over `dst = src.clone()`. Pair long-lived buffers with
  `shrink_to` hysteresis so transient multi-MB spikes release memory.
- **Steal ownership & split borrows:** Use `std::mem::take` / `std::mem::replace`
  across `&mut self` transitions, and pass disjoint struct fields rather than
  cloning collections to satisfy the borrow checker.
- **Zero-`unsafe` bounds-check elimination:** In pixel, `wl_shm`, and glyph
  atlas loops, slice once before the loop (`&mut buf[..pixels * 4]`) and iterate
  with `chunks_exact` / `chunks_exact_mut` or `.zip(...)` instead of indexed
  `buf[i * 4 + c]`.
- **Bounded batching:** Drain event/IPC channels in bounded batches per frame
  tick, coalescing superseded state so bursts neither multiply layouts nor
  starve the frame clock.
- **In-place collection ops:** Pre-size known capacities (`Vec::with_capacity`,
  or fallible `try_reserve_exact` with checked math on untrusted IPC/wire
  counts). Prefer `Vec::retain`, `extend_from_slice`, and `VecDeque::pop_front`
  over `.filter().collect()` or O(N) `Vec::remove(0)`.
- **Lazy fallbacks:** Use `unwrap_or_else`, `ok_or_else`, `or_else`, and
  `map_or_else` whenever the fallback allocates, formats, or scans.
- **Single-allocation frozen data:** Prefer `Box<str>`, `Box<[T]>`, `Arc<str>`,
  and `Arc<[T]>` over `Arc<String>` / `Arc<Vec<T>>` (which pay two allocations
  and two pointer hops) for immutable data.

## 3. Layout, Errors & Async Frames

- **Keep `Result` and enum sizes lean:** If a rare rich error variant inflates
  every `Result` across a call tree, box the inner payload
  (`struct MyError(Box<MyErrorInner>)`). Box oversized cold enum variants when
  one arm dominates the enum size.
- **Bound `async fn` future sizes:** Scope scratch buffers inside synchronous
  `{ ... }` blocks before `.await`, and wrap large cold sub-futures in
  `Box::pin(...)` so outer state machines stay compact.
- **Niche-packed handles:** For dense arena/window/output indices, wrap
  `NonZeroU32` (`#[repr(transparent)]`) so `Option<Id>` is 4 bytes instead of
  16 bytes (`Option<usize>`).
- **Diagnostics & outlining:** Put `#[track_caller]` on index/handle getters so
  precondition panics blame the caller. Move rare slow paths (error formatting,
  cold init, cache growth) into `#[cold] #[inline(never)]` helpers on hot paths;
  avoid `#[inline(always)]` without benchmarks.

## 4. Strings, Formatting, Sorting & Serde

- **Avoid `format!` in hot paths:** Push directly into a pre-sized `String`, use
  zero-alloc `Display` adapters instead of `.map(...).collect::<Vec<_>>().join()`,
  and key lookup maps on typed tuples instead of formatted strings.
- **Infallible `String` writes:** Use `write!(out, ...).ok();` instead of
  `let _ = write!(...);`.
- **Cheap string scanning:** Prefer `eq_ignore_ascii_case`, `is_ascii()` fast
  paths (preserving Unicode fallback for non-ASCII), `split_once` /
  `strip_prefix`, and single-scan `Cow<'_, str>` over chained
  `.replace().replace()` or `.split().collect::<Vec<_>>()`.
- **Deterministic sorting:** Use zero-alloc `sort_unstable*` or O(N)
  `select_nth_unstable*` only on total orders (`f32::total_cmp` for floats);
  keep stable `sort*` whenever equal-key visual/stacking order matters.
- **Stream Serde:** Write JSON directly via `serde_json::to_writer` into a
  `BufWriter` (with explicit `.flush()?`) or reusable `Vec<u8>`. When a
  `serde_json::Value` already exists, call `T::deserialize(&val)` instead of
  `serde_json::from_value(val.clone())`.

## 5. Linux Filesystem & I/O Safety

- **No TOCTOU pre-checks:** Skip `exists()` / `is_file()` before opening; open
  directly (`create_new(true)` for exclusive writes) and match `io::ErrorKind`.
- **Untrusted local paths:** When reading user/external/ephemeral files (themes,
  thumbnails, cache inputs), open with `O_NOFOLLOW | O_NONBLOCK`, verify
  `file.metadata()?.file_type().is_file()`, and bound reads with
  `file.take(limit + 1)` to guard against symlinks, FIFO hangs, and unbounded
  memory growth.
- **Cheap directory walks:** Inspect `entry.file_type()` in `fs::read_dir` loops
  to avoid extra `stat` syscalls.
- **Explicit flushes:** Wrap multi-write file/pipe sinks in `BufWriter` and
  always call `.flush()?` explicitly rather than relying on `Drop`.

## 6. `unsafe` & Strict Provenance

- **Quarantine strictly:** Keep `unsafe` rare, minimal, and confined to FFI,
  Vulkan/GPU, `wl_shm`, PipeWire, PAM, or `pre_exec` boundaries with
  `#[expect(unsafe_code, reason = "...")]`, one unsafe op per block, and
  `// SAFETY:` comments.
- **Strict Provenance:** Read pointer addresses with `.addr()`, adjust with
  `with_addr` / `map_addr` / `wrapping_byte_add`, represent integer sentinels
  with `ptr::without_provenance_mut`, and convert references via `ptr::from_ref`
  / `ptr::from_mut` (avoid `ptr as usize` / `addr as *mut T`).
- **No transient invalid references:** Project fields on `MaybeUninit<T>` or FFI
  structs via `&raw const (*ptr).field` / `&raw mut (*ptr).field` — never form
  `&T` / `&mut T` to uninitialized, unaligned, or concurrently mutated memory.
- **Full-slice FFI provenance:** Pass `slice[offset..].as_ptr()` (never
  `ptr::from_ref(&slice[offset])`) to multi-byte C/Vulkan/`wl_shm`/PipeWire
  reads and writes.
- **Unaligned bytes & unwind safety:** Read wire/header byte streams via
  `ptr.cast::<T>().read_unaligned()`, `from_le_bytes`, or `bytemuck` (never cast
  `*const u8` directly to `&Header`). Keep `unsafe` buffer mutations unwind-safe
  (valid lengths and RAII cleanup guards before any fallible/panicking step).
