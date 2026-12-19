#!/usr/bin/env python3
"""Generate a CycloneDX 1.5 SBOM from `cargo metadata`.

Usage:
    python tools/generate-sbom.py --output diff-everything-sbom.cdx.json

The workspace and all locked third-party crates are listed as CycloneDX
components with `pkg:cargo/...` package URLs. The dependency graph comes from
`cargo metadata` and is written to the `dependencies` array. The script uses
only the Python standard library so it works on every GitHub-hosted runner
without installing extra tools.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import subprocess
import sys
from pathlib import Path


def cargo_metadata(
    manifest_path: str | None,
    no_default_features: bool,
    all_features: bool,
    features: str | None,
) -> dict:
    command = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if manifest_path:
        command += ["--manifest-path", manifest_path]
    if no_default_features:
        command.append("--no-default-features")
    if all_features:
        command.append("--all-features")
    if features:
        command += ["--features", features]
    output = subprocess.run(
        command,
        check=True,
        capture_output=True,
        encoding="utf-8",
    )
    return json.loads(output.stdout)


def purl(name: str, version: str) -> str:
    return f"pkg:cargo/{name}@{version}"


def build_sbom(metadata: dict, timestamp: str) -> dict:
    packages = metadata["packages"]
    workspace_members = set(metadata.get("workspace_members", []))
    by_id = {package["id"]: package for package in packages}

    components = []
    for package in sorted(packages, key=lambda item: (item["name"], item["version"])):
        component = {
            "type": "application" if package["id"] in workspace_members else "library",
            "bom-ref": purl(package["name"], package["version"]),
            "name": package["name"],
            "version": package["version"],
            "purl": purl(package["name"], package["version"]),
        }
        licenses = []
        if package.get("license"):
            licenses.append({"expression": package["license"]})
        elif package.get("license_file"):
            licenses.append({"license": {"name": package["license_file"]}})
        if licenses:
            component["licenses"] = licenses
        if package.get("repository"):
            component["externalReferences"] = [
                {"type": "vcs", "url": package["repository"]}
            ]
        components.append(component)

    root_package = next(
        (by_id[item] for item in workspace_members if by_id[item]["name"] == "diff-cli"),
        by_id[next(iter(workspace_members))],
    )
    root_ref = purl(root_package["name"], root_package["version"])

    dependencies = []
    resolve = metadata.get("resolve") or {}
    for node in resolve.get("nodes", []):
        package = by_id[node["id"]]
        depends_on = sorted(
            {
                purl(by_id[dep]["name"], by_id[dep]["version"])
                for dep in node.get("dependencies", [])
                if dep in by_id
            }
        )
        dependencies.append(
            {
                "ref": purl(package["name"], package["version"]),
                "dependsOn": depends_on,
            }
        )
    dependencies.sort(key=lambda item: item["ref"])

    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": {
                "components": [
                    {
                        "type": "application",
                        "name": "tools/generate-sbom.py",
                    }
                ]
            },
            "component": {
                "type": "application",
                "bom-ref": root_ref,
                "name": "diff-everything",
                "version": root_package["version"],
                "purl": root_ref,
            },
        },
        "components": components,
        "dependencies": dependencies,
    }


def default_timestamp() -> str:
    epoch = os.environ.get("SOURCE_DATE_EPOCH")
    if epoch:
        moment = dt.datetime.fromtimestamp(int(epoch), tz=dt.timezone.utc)
    else:
        moment = dt.datetime.now(tz=dt.timezone.utc)
    return moment.replace(microsecond=0).isoformat().replace("+00:00", "Z")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, help="Path for the CycloneDX JSON file")
    parser.add_argument(
        "--timestamp",
        default=default_timestamp(),
        help="RFC 3339 UTC timestamp (defaults to SOURCE_DATE_EPOCH or now)",
    )
    parser.add_argument(
        "--manifest-path",
        help="Cargo manifest selecting the feature combination (for example crates/diff-cli/Cargo.toml)",
    )
    parser.add_argument(
        "--no-default-features",
        action="store_true",
        help="Pass --no-default-features to cargo metadata",
    )
    parser.add_argument(
        "--all-features",
        action="store_true",
        help="Pass --all-features to cargo metadata",
    )
    parser.add_argument(
        "--features",
        help="Comma/space separated features passed to cargo metadata",
    )
    args = parser.parse_args()

    metadata = cargo_metadata(
        args.manifest_path,
        args.no_default_features,
        args.all_features,
        args.features,
    )
    sbom = build_sbom(metadata, args.timestamp)
    path = Path(args.output)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {path} ({len(sbom['components'])} components)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
