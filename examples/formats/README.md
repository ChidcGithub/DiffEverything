# DiffEverything extended-format examples

Small old/new input pairs for trying the format families added in the
extended-format batches. Run from the repository root with the built binary
(`cargo build --release --all-features -p diff-cli`) or a release package:

```powershell
$exe = ".\target\release\diff-everything.exe"

# JSON Lines records
& $exe examples\formats\jsonl\old.jsonl examples\formats\jsonl\new.jsonl --no-color

# .env / properties
& $exe examples\formats\env\old.env examples\formats\env\new.env --no-color

# Markdown blocks
& $exe examples\formats\markdown\old.md examples\formats\markdown\new.md --no-color

# Subtitles
& $exe examples\formats\subtitle\old.srt examples\formats\subtitle\new.srt --no-color

# HCL / Terraform
& $exe examples\formats\hcl\old.tf examples\formats\hcl\new.tf --no-color

# BSON / MIDI / NumPy / safetensors / GGUF / ONNX
& $exe examples\formats\bson\old.bson examples\formats\bson\new.bson --no-color
& $exe examples\formats\midi\old.mid examples\formats\midi\new.mid --no-color
& $exe examples\formats\numpy\old.npy examples\formats\numpy\new.npy --no-color
& $exe examples\formats\safetensors\old.safetensors examples\formats\safetensors\new.safetensors --no-color
& $exe examples\formats\gguf\old.gguf examples\formats\gguf\new.gguf --no-color
& $exe examples\formats\onnx\old.onnx examples\formats\onnx\new.onnx --no-color

# X.509 certificates (PEM and DER; cross-format PEM/DER can compare equal)
& $exe examples\formats\certificate\old.pem examples\formats\certificate\new.pem --no-color
& $exe examples\formats\certificate\old.pem examples\formats\certificate\old.der --no-color

# Image container/animation metadata (first frame matches, frame count differs)
& $exe examples\formats\image-animation\old.gif examples\formats\image-animation\new.gif --no-color

# LZMA-Alone compressed text; the inner format is detected after decompression
& $exe examples\formats\compression\old.txt.lzma examples\formats\compression\new.txt.lzma --no-color

# New tree-sitter grammars (run with --mode token/tree/graph)
& $exe examples\formats\syntax\old.kt examples\formats\syntax\new.kt --mode token --ignore-comments --no-color
& $exe examples\formats\syntax\old.php examples\formats\syntax\new.php --mode token --ignore-comments --no-color
& $exe examples\formats\syntax\old.sql examples\formats\syntax\new.sql --mode token --ignore-comments --no-color
& $exe examples\formats\syntax\old.ps1 examples\formats\syntax\new.ps1 --mode token --ignore-comments --no-color

# Model examples also show per-tensor statistics (`stats`/`summary`) and
# pairwise numeric deltas for matching tensors.

# JSON report and lazy minimal-memory mode
& $exe examples\formats\onnx\old.onnx examples\formats\onnx\new.onnx --format json --lazy
```

All example pairs should exit with code `1` (differences); comparing an `old`
file with itself should exit `0`. Use `-y`/`--detail full` only when testing
decompilation flows.
