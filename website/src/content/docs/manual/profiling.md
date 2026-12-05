---
title: Profiling a scan
description: "Profiling a slow scan with the profiling build profile and samply."
---

This page is the same text as `basemind manual profiling`, which a binary prints offline.

A scan that takes far longer than the size of the repository suggests needs a profile, not a guess.
This page covers recording one, reading it, and the cheaper first look at the scan's own timing and
memory lines. It is for people working on or operating basemind; an agent has no use for it.

## First look: the scan's own numbers

Before recording anything, read what the scan already reports.

- The scan summary prints the wall time of each phase (walk, extract, resolve and the rest of the
  `PHASE_*` vocabulary), so the slow phase is named without a profiler. A phase that dominates is
  where to point the profiler.
- `basemind scan -v` (or `RUST_LOG=info`) writes a `memory` line every 5 seconds with `rss_mb`,
  `window_peak_mb`, `process_peak_rss_mb` and the ceiling. An extra line is written whenever the
  footprint jumps by 1 GB, so a spike is on the record even if the process is killed. Read the
  lines next to the phase breadcrumb to see which phase grew.
- The scan summary also reports the peak footprint per phase, folded from the same samples. A
  transient shorter than the sampling interval can be missed; a line-by-line `memory` trawl and the
  phase peaks agree on anything that lasts a few seconds.

Compare `real`, `user` and `sys` from `time basemind scan`. `user` far above `real` is healthy
parallelism; `sys` that is a large share of `user` points at the kernel (see below).

## Build for profiling

The `profiling` cargo profile inherits `release`, so it has the same optimization levels and link
settings, and adds line tables (`debug = "line-tables-only"`), no stripping and a packed `.dSYM` on
macOS. Unwinding stays on. The release profile is unchanged; nothing but `--profile profiling`
selects the new one.

```sh
cargo build --profile profiling --features full --bin basemind
```

The binary is `target/profiling/basemind`. Samplers walk the stack with unwind tables, which release
code has. For deeper or cleaner stacks through code without them, build with frame pointers:

```sh
RUSTFLAGS="-C force-frame-pointers=yes" cargo build --profile profiling --features full --bin basemind
```

That flag is not in `.cargo/config.toml` because it would apply to every build, tests included.
Changing `RUSTFLAGS` rebuilds every dependency.

## Record

`scripts/profile.sh` builds the profile and records one command:

```sh
scripts/profile.sh /path/to/repo            # a cold scan
scripts/profile.sh /path/to/repo rescan
scripts/profile.sh /path/to/repo -- code grep needle --root /path/to/repo
```

It uses `samply` (`cargo install samply`) and falls back to the `xctrace` Time Profiler when samply
is missing. Environment knobs: `PROFILE_FEATURES` (default `full`), `PROFILE_OUT` (where the
profile and data home go), `PROFILE_NO_BUILD=1`, `PROFILE_OPEN=1`, `PROFILE_FRAME_POINTERS=1`. The
script prints the profile path and how to open it.

### Isolated data home

The script sets `BASEMIND_DATA_HOME` and `BASEMIND_COMMS_DIR` to a fresh temporary directory, so
the run neither reads nor writes the cache of any real workspace, and a `scan` is always cold. That
makes runs comparable, and it means a `rescan` recorded this way starts from nothing; to profile a
warm rescan, run the scan and the rescan in one `PROFILE_OUT` with `PROFILE_NO_BUILD=1`, giving the
same `PROFILE_OUT` both times.

## Read the profile

`samply load <profile.json.gz>` serves the profile in the Firefox Profiler.

- **Call Tree** with "Invert call stack" lists the functions with the most self time first. Start
  there: a hot function in tree-sitter, the fjall/lsm-tree commit path, hashing or the resolver is
  expected; one in an allocator, a lock or `memcpy` suggests contention or copying.
- **Flame Graph** shows which callers own the time. Select a phase's thread or time range first so
  the other phases do not dilute it.
- Frames that show as hex addresses were not symbolized: check that `target/profiling/basemind.dSYM`
  sits beside the binary and that the binary was not rebuilt after recording.
- With release code generation, inlining merges small functions into their callers, so a line
  attributed to a large function may belong to a helper. The line tables name the source line.

`xctrace` output is an Instruments `.trace`; open it with `open <profile>.trace` and use the Time
Profiler's call tree the same way.

## Recipe: samply with a Chrome trace

The two profiles answer different questions, so record them together. The Chrome trace
(`basemind manual trace-file`) says which phase and which span is wide; the samply profile says
which function inside that span burns the CPU. Use the trace to choose the time range, then read
the samply profile inside it.

1. Build with both the profiling profile and the `profiling` feature, with frame pointers for clean
   stacks:

   ```sh
   RUSTFLAGS="-C force-frame-pointers=yes" cargo build --profile profiling --features full,profiling --bin basemind
   ```

2. Record the scan with the trace file on, under samply, in a fresh isolated data home so the scan
   is cold. `BASEMIND_TRACE` names a file whose directory must exist, and a data home left by an
   earlier run makes the first scan warm, so start from a new empty directory each time and use it
   for both commands:

   ```sh
   prof=$(mktemp -d)
   export BASEMIND_DATA_HOME="$prof/data" BASEMIND_COMMS_DIR="$prof/comms"
   BASEMIND_TRACE=$prof/cold.trace.json \
     samply record --save-only -o $prof/cold.json.gz -- target/profiling/basemind scan --root <repo>
   BASEMIND_TRACE=$prof/warm.trace.json \
     samply record --save-only -o $prof/warm.json.gz -- target/profiling/basemind scan --root <repo>
   ```

   The second run, in the same data home, is the warm no-change rescan.

3. Load `cold.trace.json` in `https://ui.perfetto.dev`. The `scan_phase` spans give each phase's
   start and duration; note the widest. The trace holds span names, times and span fields (the
   workspace key, the view, the phase and lane names), but no file paths.

4. Run `samply load $prof/cold.json.gz`, select the phase's time range on the timeline and open
   the inverted Call Tree. Phases that run on the worker pool show as many threads; select them
   all.

A phase that is wide in the trace but thin in the profile was waiting (a lock, I/O, a join), not
computing. The Chrome trace holds application spans only, not scheduler state, so it cannot say
which; record a System Trace (see System time below) and read its Thread State. A phase thin in the trace but heavy in `user` CPU is parallel work; compare its wall time to
its CPU seconds to see how many cores it kept busy.

### Symbolicating with atos

samply symbolicates on load, which needs the binary and its `.dSYM` at the recorded path. A profile
moved to another machine, or recorded after the binary was rebuilt, shows hex addresses. Resolve
those by hand with `atos`, the macOS symbolicator:

```sh
dwarf=target/profiling/basemind.dSYM/Contents/Resources/DWARF/basemind
atos -o "$dwarf" -arch arm64 -l <load-address> <address> [<address> ...]
```

- `<address>` is the frame's address as the profile shows it. `<load-address>` is where the
  `basemind` binary was mapped in the recorded process. In the Firefox Profiler, the library's
  start address is in the frame's tooltip; in the profile file, it is the `basemind` entry under
  `libs`. Pass the address as `0x...`.
- The `.dSYM` must come from the same build as the recorded binary. Run
  `dwarfdump --uuid target/profiling/basemind` before recording and keep the UUID, then compare it
  with `dwarfdump --uuid "$dwarf"`; the two must match. Comparing the current binary with the
  current `.dSYM` proves nothing after a rebuild, which changes both. Copy the binary and its
  `.dSYM` aside when profiles must stay symbolicatable.
- `atos` prints `function (in basemind) (file.rs:line)`. A line attributed to a large function may
  belong to an inlined helper; the file and line name the actual source.
- Use `-arch x86_64` on an Intel Mac. Many addresses at once are one call: pass them all, or read
  them from a file with `-f addresses.txt`.

On Linux the equivalent is `addr2line -e target/profiling/basemind -f -C -i <offset>` with the
offset from the load address.

## System time

A scan that spends most of its CPU in the kernel (`sys` in the hundreds of seconds) is doing
something the user-space profile only shows indirectly, as time inside `read`, `open`, `stat`,
`mmap`, `madvise`, `fsync` and `futex` frames. Likely sources are many small file reads and
`stat` calls, page faults from allocation and mapping churn, filesystem sync on the store, and
scheduler or lock contention from more worker threads than cores.

To look closer:

- `sample <pid> 10 -file out.txt` takes a 10-second stack sample of a running scan with kernel
  frames collapsed into their syscall; run it a few times during the slow phase.
- `xctrace record --template 'System Trace' --output sys.trace --launch -- target/profiling/basemind scan --root <repo>`
  records syscalls, page faults and scheduling. In Instruments, the System Calls and Virtual Memory
  tracks give counts and time per call, and the Thread State view shows threads blocked instead of
  running.
- Compare against a scan with fewer workers (the `[resources]` settings) to see whether `sys` grows
  with the thread count, which indicates contention rather than work.

## Memory

The profiler above answers where the time goes, not where the memory goes. For memory, use the
`memory` log lines and the per-phase peaks described at the top of this page. They show which phase
grew and by how much; the ceiling and hard-footprint settings are in `basemind manual indexing`.
For allocation call sites, the `xctrace` Allocations template can record the same binary:

```sh
xctrace record --template 'Allocations' --output alloc.trace --launch -- target/profiling/basemind scan --root <repo>
```

Recording allocations slows the scan by a large factor, so use a smaller repository.
