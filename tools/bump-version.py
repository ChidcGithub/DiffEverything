#!/usr/bin/env python3
"""Bump the DiffEverything package version and release codename.

Usage:
    python tools/bump-version.py 2.0.0-indev Cyprus
    python tools/bump-version.py --check
    python tools/bump-version.py 2.0.0-indev Cyprus --check

The script updates every place that names the current package version or
release codename: Cargo.toml, Cargo.lock, the CLI/version constants, the
version test, the README and the architecture document. Historical release
notes in docs/VERIFICATION.md are intentionally left untouched.

With `--check` and no positional arguments, the expected values are read from
Cargo.toml and crates/diff-core/src/model.rs, which makes it suitable for CI
and the release workflow.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

VERSION_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")
CODENAME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9]*$")


def current_metadata() -> tuple[str, str]:
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    version_match = re.search(r'^version = "([^"]+)"', cargo, flags=re.MULTILINE)
    model = (ROOT / "crates/diff-core/src/model.rs").read_text(encoding="utf-8")
    codename_match = re.search(
        r'^pub const TOOL_CODENAME: &str = "([^"]+)";', model, flags=re.MULTILINE
    )
    if not version_match or not codename_match:
        raise SystemExit("could not read the current version/codename")
    return version_match.group(1), codename_match.group(1)


def replace_exact(
    text: str, pattern: str, replacement: str, expected: int, path: Path
) -> str:
    updated, count = re.subn(pattern, replacement, text, flags=re.MULTILINE)
    if count != expected:
        raise SystemExit(
            f"{path}: pattern {pattern!r} matched {count} time(s), expected {expected}"
        )
    return updated


def transform(version: str, codename: str) -> dict[Path, str]:
    version_re = r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?"
    codename_re = r"[A-Za-z][A-Za-z0-9]*"

    files: dict[Path, str] = {}

    def load(relative: str) -> tuple[Path, str]:
        path = ROOT / relative
        with path.open("r", encoding="utf-8", newline="") as handle:
            # Work in LF internally so `--check` passes on CRLF checkouts.
            return path, handle.read().replace("\r\n", "\n")

    path, text = load("Cargo.toml")
    text = replace_exact(
        text,
        rf'^(version = "){version_re}(")',
        rf"\g<1>{version}\g<2>",
        1,
        path,
    )
    files[path] = text

    path, text = load("Cargo.lock")
    text = replace_exact(
        text,
        rf'^(name = "diff-(?:cli|core|engine|packed-syntax)"\nversion = "){version_re}(")',
        rf"\g<1>{version}\g<2>",
        4,
        path,
    )
    files[path] = text

    path, text = load("crates/diff-core/src/model.rs")
    text = replace_exact(
        text,
        rf'(pub const TOOL_CODENAME: &str = "){codename_re}(")',
        rf"\g<1>{codename}\g<2>",
        1,
        path,
    )
    text = replace_exact(
        text,
        rf'(pub const TOOL_VERSION: &str = concat!\(env!\("CARGO_PKG_VERSION"\), " \(){codename_re}(\)"\);)',
        rf"\g<1>{codename}\g<2>",
        1,
        path,
    )
    files[path] = text

    path, text = load("crates/diff-cli/src/main.rs")
    text = replace_exact(
        text,
        rf'(" \(){codename_re}(\) built ")',
        rf"\g<1>{codename}\g<2>",
        1,
        path,
    )
    text = replace_exact(
        text,
        rf'(" \(){codename_re}(\)\\n")',
        rf"\g<1>{codename}\g<2>",
        1,
        path,
    )
    files[path] = text

    path, text = load("crates/diff-cli/tests/cli.rs")
    text = replace_exact(
        text,
        rf"{version_re} \({codename_re}\)",
        f"{version} ({codename})",
        3,
        path,
    )
    files[path] = text

    path, text = load("README.md")
    text = replace_exact(
        text,
        r"(\*\*Current release: )[^*]+(\*\*)",
        rf"\g<1>{version} ({codename})\g<2>",
        1,
        path,
    )
    text = replace_exact(
        text,
        rf"(diff-everything ){version_re} \({codename_re}\)( built )",
        rf"\g<1>{version} ({codename})\g<2>",
        1,
        path,
    )
    text = replace_exact(
        text,
        rf"(DiffEverything ){version_re} \({codename_re}\)",
        rf"\g<1>{version} ({codename})",
        2,
        path,
    )
    files[path] = text

    path, text = load("docs/ARCHITECTURE.md")
    text = replace_exact(
        text,
        r"(- The package/display version is `)[^`]+(`, codename `)[^`]+(`)",
        rf"\g<1>{version}\g<2>{codename}\g<3>",
        1,
        path,
    )
    files[path] = text

    return files


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", nargs="?", help="SemVer package version, e.g. 2.0.0-indev")
    parser.add_argument("codename", nargs="?", help="Release codename, e.g. Cyprus")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify files already match; do not write",
    )
    args = parser.parse_args()

    if args.version is None and args.codename is None:
        if not args.check:
            parser.error("version and codename are required unless --check is used")
        args.version, args.codename = current_metadata()
    elif args.version is None or args.codename is None:
        parser.error("version and codename must be provided together")

    if not VERSION_RE.match(args.version):
        parser.error(f"invalid SemVer version: {args.version!r}")
    if not CODENAME_RE.match(args.codename):
        parser.error(f"invalid codename: {args.codename!r}")

    files = transform(args.version, args.codename)
    stale = []
    for path, expected in files.items():
        with path.open("r", encoding="utf-8", newline="") as handle:
            raw = handle.read()
        newline = "\r\n" if "\r\n" in raw else "\n"
        current = raw.replace("\r\n", "\n")
        if current != expected:
            stale.append(path)
            if not args.check:
                payload = expected if newline == "\n" else expected.replace("\n", newline)
                with path.open("w", encoding="utf-8", newline="") as handle:
                    handle.write(payload)
    relative = [str(path.relative_to(ROOT)).replace("\\", "/") for path in stale]
    if args.check:
        if stale:
            print("version metadata is stale in: " + ", ".join(relative))
            return 1
        print(f"version metadata matches {args.version} ({args.codename})")
        return 0
    if not stale:
        print(f"already at {args.version} ({args.codename})")
    else:
        print("updated: " + ", ".join(relative))
    return 0


if __name__ == "__main__":
    sys.exit(main())
