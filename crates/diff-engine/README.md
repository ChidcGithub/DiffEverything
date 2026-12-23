# diff-engine

Experimental zero-dependency diff engine focused on nanosecond-scale fast paths.

- `fast_diff(old, new)` trims the common prefix/suffix without allocation using
  word-at-a-time XOR scans.
- `DiffEngine::diff_bytes(old, new)` returns a complete `EditOp` script using
  bounded Myers O((N+M)D) over the changed middle, with pure insert/delete and
  single-byte substitution fast paths and a `truncated` replacement fallback
  when the edit-distance cap is exceeded.

## Benchmark

```powershell
cargo run --release -p diff-engine --bin diff-engine-bench
```

## Tests

```powershell
cargo test -p diff-engine
```
