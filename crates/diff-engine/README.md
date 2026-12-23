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
    small-file engine. Unmatched large gaps are recursively subdivided with
    smaller chunk sizes before falling back to one valid replacement.
  - `AutoDiff::strategy` reports `Direct`, `SmallFile`, or
    `Chunked { chunks, anchors, small_files }`.
- `AutoDiffEngine::diff_tokens(old, new)` applies the same dispatch to token
  sequences (used by `diff-core` for large repetitive text-line ranges that
  have no unique line anchors). It first tries exact bounded token Myers within
  `token_exact_work_budget`, preserving minimal edit scripts for large sparse
  line diffs, and switches to small-file chunking only when that budget is
  exceeded.

## Benchmark

```powershell
cargo run --release -p diff-engine --bin diff-engine-bench
```

The benchmark includes the sub-100 ns fast paths plus large-diff auto-dispatch
comparisons (sparse 512 KiB edits and dense 64 KiB replacement).

## Tests

```powershell
cargo test -p diff-engine
```
