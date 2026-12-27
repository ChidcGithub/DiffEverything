# Releasing DiffEverything

Releases are cut from a tag on `main`. The tag-triggered workflow
`.github/workflows/release.yml` validates version metadata, runs Clippy and the
test suite for each build variant on Windows, Linux and macOS, builds the
release binaries, emits SBOMs/checksums/attestations, and creates the GitHub
release. The macOS job is optional (`continue-on-error: true`): if it fails or
is cancelled (for example when a macOS runner is unavailable), the release job
still publishes the Windows and Linux artifacts and simply omits macOS assets.
The workflow can also be dispatched manually for an existing tag with
`workflow_dispatch` and the `tag` input.

## Build variants

Every release builds three Cargo feature combinations per platform:

| Variant | Cargo flags | Capabilities |
|---|---|---|
| `minimal` | `--no-default-features` | Local comparisons and all non-optional formats; no Tree-sitter grammars, no HTTP(S)/remote inputs, no PDF fallback/report PDF |
| `standard` (default) | `--no-default-features --features syntax-core` | `minimal` + Tree-sitter for Rust, Python, JavaScript, C, Go, Java, Lua |
| `full` | `--all-features` | `standard` + `syntax-full` languages (including Kotlin, PHP, SQL, PowerShell, Scala, Dart, Elixir, Haskell, Zig), `linked-input`, `remote`, `pdf-report`, `pdf-fallback` |

## Version rules

- The package version lives in `Cargo.toml` (`[workspace.package] version`).
- The codename lives in `crates/diff-core/src/model.rs` (`TOOL_CODENAME`).
- Prerelease versions use a SemVer hyphen suffix such as `2.0.0-indev1219` or
  `2.0.0-rc.1`. A version containing `-` is published as a GitHub **pre-release**
  and is not marked Latest.
- Stable versions are `X.Y.Z` and are marked Latest.
- Tags use the `v` prefix: `v2.0.0-indev1219`, `v2.0.0`.

## Cutting a release

1. Bump the package version, codename, README, architecture note, version-test
   strings, and `Cargo.lock` in one step:

   ```powershell
   python tools/bump-version.py 2.0.0-indev1219 Cyprus
   python tools/bump-version.py --check
   ```

2. Add or update `docs/releases/v<TAG>.md` with release notes (used verbatim by
   the workflow). Update the new `docs/VERIFICATION.md` section with test/smoke
   results after running them.
3. Run locally for every feature combination:

   ```powershell
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo clippy --workspace --all-targets --locked --all-features -- -D warnings
   cargo test --workspace --locked --no-default-features
   cargo test --workspace --locked
   cargo test --workspace --locked --all-features
   cargo build --release --locked -p diff-cli --no-default-features
   cargo build --release --locked -p diff-cli --no-default-features --features syntax-core
   cargo build --release --locked -p diff-cli --all-features
   powershell -ExecutionPolicy Bypass -File scripts\smoke-test.ps1 -Exe target\release\diff-everything.exe
   ```

   The repository smoke script targets the full-feature binary; build
   `--all-features` before running it.
4. Commit the release notes and version bump, tag the version commit, and push
   both `main` and the tag:

   ```powershell
   git tag -a v2.0.0-indev1219 -m "2.0.0-indev1219 (Cyprus)"
   git push origin main
   git push origin v2.0.0-indev1219
   ```

   The tag must match `Cargo.toml` (`v` + package version); the preflight job
   fails otherwise.
5. The release workflow creates the GitHub release and uploads, for every
   variant (`minimal`, `standard`, `full`):

   - `diff-everything-<version>-<variant>-x86_64-pc-windows-msvc.zip`
   - `diff-everything-<version>-<variant>-x86_64-unknown-linux-gnu.tar.gz`
   - `diff-everything-<version>-<variant>-aarch64-apple-darwin.tar.gz`
   - `diff-everything-<version>-<variant>-sbom.cdx.json` (CycloneDX 1.5)
   - `SHA256SUMS` covering every archive and SBOM
   - GitHub build-provenance attestations for the archives

   Verify the release:

   ```powershell
   gh release view v2.0.0-indev1219 --json tagName,name,isDraft,isPrerelease,url,assets
   ```

6. Commit the artifact/verification record separately on `main` (the tag stays
   on the version commit).

## Manual verification

- `tools/bump-version.py --check` runs in CI and in the release preflight job.
- `tools/generate-sbom.py --output <file> --manifest-path crates/diff-cli/Cargo.toml [feature flags]`
  reads `cargo metadata --locked` for the selected feature combination and
  writes a CycloneDX 1.5 SBOM without external tools.
- To rebuild locally with the same inputs, set `SOURCE_DATE_EPOCH` for a
  reproducible build timestamp; the build script embeds it in `--version`/`-V`.
