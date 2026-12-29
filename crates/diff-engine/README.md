# diff-engine

Experimental zero-dependency diff engine focused on nanosecond-scale fast paths.

- `fast_diff(old, new)` trims the common prefix/suffix without allocation using
  word-at-a-time XOR scans.
- `DiffEngine::diff_bytes(old, new)` returns a complete `EditOp` script using
  bounded Myers O((N+M)D) over the changed middle, with pure insert/delete and
  single-byte substitution fast paths and a `truncated` replacement fallback
  when the edit-distance cap is exceeded.
- `AutoDiffEngine::diff(old, new)` / `auto_diff(old, new)` automatically
  dispatch:
  - equal, one-sided and single-byte edits use the direct fast paths;
  - changed middles within `small_file_limit` (default 4 KiB) use the exact
    bounded Myers small-file path;
  - larger changed middles switch to content-defined chunking: matching chunks
    become anchors, and only the small gaps between anchors are diffed by the
    small-file engine. Anchor selection scores bounded candidate runs near the
    expected local diagonal, verifies bytes before emitting an anchor, rejects
    isolated far jumps, and keeps exact-diagonal matches stable across repeated
    content. High-entropy gaps are recursively subdivided with smaller chunk
    sizes (gated by a cheap chunk-prefix overlap probe) before falling back to
    one valid replacement. Byte chunk splitting uses whole-input lanes up to
    1 MiB and bounded 64 KiB blocks above that so candidate memory stays
    constant on large inputs.
  - `AutoDiff::strategy` reports `Direct`, `SmallFile`, or
    `Chunked { chunks, anchors, small_files }`.
- `AutoDiffEngine::diff_tokens(old, new)` applies the same dispatch to token
  sequences (used by `diff-core` for large repetitive text-line ranges that
  have no unique line anchors). It first tries exact bounded token Myers within
  `token_exact_work_budget`, preserving minimal edit scripts for large sparse
  line diffs, and switches to small-file chunking only when that budget is
  exceeded. Token splitting selects a shared short-window mask per pair (with a
  fixed-size local-minimum fallback for repetitive/constant streams), avoids a
  whole-input rolling-hash vector, and uses the same run-verified diagonal
  anchor matcher.

## Benchmark

```powershell
cargo run --release -p diff-engine --bin diff-engine-bench
```

The benchmark includes the sub-100 ns fast paths, large-diff auto-dispatch
comparisons (sparse 512 KiB edits and dense 64 KiB replacement), and token
chunked dispatch on periodic, sparse, dense and every-17th-token edits.

## Tests

```powershell
cargo test -p diff-engine
```
