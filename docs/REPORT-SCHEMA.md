# Report Schema 2.0

`DiffReport` is the only input to renderers and the machine-readable contract for
script and CI consumers. Version 2.0 introduces an explicit envelope schema
version, independent of the package/tool version.

## Schema version

- `DiffReport.schema_version` is serialized as `schema_version`. Its current value
  is `"2.0"` (`REPORT_SCHEMA_VERSION` in `crates/diff-core/src/model.rs`).
- `schema_version` uses `major.minor`:
  - **minor** changes add optional fields, new verdict keys, new `body.type`
    values or new statistics while keeping existing meanings;
  - **major** changes remove or rename fields, change a field's meaning/type, or
    alter required semantics.
- Consumers should check the major version they support, ignore unknown fields,
  and tolerate unknown enum values and `body.type` variants.
- `version` remains the tool's display version (for example
  `2.0.0-indev (Cyprus)`) and is not a compatibility signal.
- The name-only/summary JSON envelope (`changed_paths`) carries the same
  `schema_version`.

The envelope schema is published as
[`docs/diff-report-v2.schema.json`](diff-report-v2.schema.json). A unit test
checks that its required fields and `const` schema version match the rendered
envelope.

## Envelope fields

| Field | Type | Notes |
|---|---|---|
| `schema_version` | string | `"2.0"` |
| `tool` | string | `"DiffEverything"` |
| `version` | string | Tool display version including codename |
| `left`, `right` | object | `{ path, kind, size }` |
| `status` | enum | `equal`, `different`, `unsupported`, `error` |
| `verdict` | enum | Added by the JSON renderer: `identical`, `minimal_changes`, `minor_changes`, `different`, `mostly_different`, `completely_different`, `unsupported`, `error` |
| `summary` | object | Non-negative counters such as `files_compared`, `files_changed`, line/table/workbook/token/tree/notebook/audio counts |
| `root` | object | Recursive diff node: `label`, `status`, `body`, `completeness`, optional `decompiled`, optional `renamed_from` |
| `warnings` | string[] | Parse/safety/limit warnings |
| `elapsed_ms` | integer | Wall time |
| `completely_different` | boolean | True when the root ratio exceeds 0.99 |
| `difference_ratio` | number \| null | Measured fraction of changed content when the format has a reliable total |
| `completeness` | enum | `complete`; `truncated` (a limit skipped part of the input; equal verdict exits `3`); or `detail_truncated` (all input was compared, but a report-detail cap omitted rendered rows/cells/hunks/changes; exit codes are unchanged) |
| `expanded_bytes` | integer | Unpacked bytes charged against the expanded-bytes budget |
| `decompiled` | object | Optional top-level decompilation/disassembly diff |
| `changed_paths` | object[] | Present in name-only/summary JSON (`{ marker, path }`) |

`ComparisonCompleteness` merge precedence is `truncated` > `detail_truncated` >
`complete`. Only `truncated` means the verdict may not cover all input; ANSI,
Markdown, HTML and unified reports place an input-truncation notice next to the
summary that names the affected limit categories (entry, depth, expanded-byte
budget, row, page, size, duplicate archive entries, scan/read incomplete) and
the first concrete limit warnings so a partial count cannot be mistaken for a
complete comparison. Detail-only truncation notices list the specific capped
units/options and affected paths; JSON continues to expose the structured
`completeness` value, body truncation flags and `warnings` without adding
envelope fields.

## Additive hash body

`--sha128` and `--sha256` emit a root `hash` body
(`body.type: "hash"`) with fields `algorithm` (`"sha128"` or `"sha256"`),
`bits` (`128` or `256`), `left`, `right` (lowercase hex digests) and `equal`.
The summary reports one compared file/entry with `files_equal` or
`files_changed` set accordingly. `--sha128` is the first 16 bytes (32 hex
characters) of the SHA-256 digest; `--sha256` is the complete 32-byte digest.
No other diff body is produced in this mode.

## Additive media fields

`image` bodies keep the existing pixel fields; new optional fields are omitted
when unused so still-image reports are unchanged:

- `metadata_only: true` when pixels could not be decoded (AVIF/HEIC/HEIF) and
  the result comes from parsed container metadata plus payload digests.
- `animation` for animated GIF/APNG/WebP: frame counts, frames compared,
  changed frame count, total pixel deltas, `decode_mode`
  (`decoded`/`partial`/`metadata-only`), `truncated`, and per-frame `frames`
  entries with frame metadata (`width`, `height`, `offset_x`, `offset_y`,
  `duration_ms`, `disposal`, `blend`, `transparent`, container `digest`,
  optional `decoded_sha256`), pixel deltas and `metadata` field changes.

## Rust API stability

The following public model types are `#[non_exhaustive]` in 2.0 so new fields or
variants can be added without a breaking change in a future minor release:

- `DiffReport`, `DiffNode`, `DiffBody`
- `DiffStatus`, `FileKind`, `ComparisonCompleteness`
- `DiffOptions`

Construct them through `DiffReport::new(...)` (then assign public fields as
needed), `DiffNode::new(...)`/builder methods, and `DiffOptions::default()` plus
field assignment. Downstream code must include a wildcard arm when matching the
non-exhaustive enums.

`diff-core`'s stable entry points are `DiffEngine`, `DiffOptions`, `DiffReport`,
the model types used by reports and the renderers. Format parser modules remain
implementation details and may change between minor releases.
