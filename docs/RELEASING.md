# Releasing DiffEverything

Releases are cut from a tag on `main`. The tag-triggered workflow
`.github/workflows/release.yml` validates version metadata, runs the test suite
on Windows, Linux and macOS, builds the release binary for each platform, emits
SBOM/checksums/attestations, and creates the GitHub release.

## Version rules

- The package version lives in `Cargo.toml` (`[workspace.package] version`).
- The codename lives in `crates/diff-core/src/model.rs` (`TOOL_CODENAME`).
- Prerelease versions use a SemVer hyphen suffix such as `2.0.0-indev` or
  `2.0.0-rc.1`. A version containing `-` is published as a GitHub **pre-release**
  and is not marked Latest.
- Stable versions are `X.Y.Z` and are marked Latest.
- Tags use the `v` prefix: `v2.0.0-indev`, `v2.0.0`.

## Cutting a release

1. Bump the package version, codename, README, architecture note, version-test
   strings, and `Cargo.lock` in one step:

   ```powershell
   python tools/bump-version.py 2.0.0-indev Cyprus
   python tools/bump-version.py --check
   ```

2. Add or update `docs/releases/v<TAG>.md` with release notes (used verbatim by
   the workflow). Update the new `docs/VERIFICATION.md` section with test/smoke
   results after running them.
3. Run locally:

   ```powershell
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo test --release --workspace
   cargo build --release
   powershell -ExecutionPolicy Bypass -File scripts\smoke-test.ps1 -Exe target\release\diff-everything.exe
   ```

4. Commit the release notes and version bump, tag the version commit, and push
   both `main` and the tag:

   ```powershell
   git tag -a v2.0.0-indev -m "2.0.0-indev (Cyprus)"
   git push origin main
   git push origin v2.0.0-indev
   ```

   The tag must match `Cargo.toml` (`v` + package version); the preflight job
   fails otherwise.

5. The release workflow creates the GitHub release and uploads:

   - `diff-everything-<version>-x86_64-pc-windows-msvc.zip`
   - `diff-everything-<version>-x86_64-unknown-linux-gnu.tar.gz`
   - `diff-everything-<version>-aarch64-apple-darwin.tar.gz`
   - `diff-everything-<version>-sbom.cdx.json` (CycloneDX 1.5)
   - `SHA256SUMS`
   - GitHub build-provenance attestations for the archives

   Verify the release:

   ```powershell
   gh release view v2.0.0-indev --json tagName,isDraft,isPrerelease,isLatest,assets
   ```

6. Commit the artifact/verification record separately on `main` (the tag stays
   on the version commit).

## Manual verification

- `tools/bump-version.py --check` runs in CI and in the release preflight job.
- `tools/generate-sbom.py --output <file>` reads `cargo metadata --locked` and
  writes a CycloneDX 1.5 SBOM without external tools.
- To rebuild locally with the same inputs, set `SOURCE_DATE_EPOCH` for a
  reproducible build timestamp; the build script embeds it in `--version`/`-V`.
