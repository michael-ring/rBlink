#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.txt for the rBlink release binaries.

Collects every crate that is compiled into rBlink (normal dependencies, for all
release targets) with `cargo metadata --locked --filter-platform`, and copies
the license, copyright and notice files each crate ships in the cargo registry.
A crate that ships no such file gets the standard text of one license it
offers (MIT preferred, then Apache-2.0, BSL-1.0, Zlib, CC0-1.0; texts in
tools/licenses/) with the copyright holders named in its Cargo.toml. A crate
whose license has no such text makes the script fail, so no release goes out
with a missing notice. Standard library only; no new tools.

Usage: tools/third_party_notices.py [output-file]   (default: THIRD-PARTY-NOTICES.txt)
"""

import json
import os
import re
import subprocess
import sys

TARGETS = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-gnu",
]
NOTICE_FILE = re.compile(r"^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)", re.IGNORECASE)
# Standard texts for crates that ship no license file, in order of preference.
FALLBACK_LICENSES = ["MIT", "Apache-2.0", "BSL-1.0", "Zlib", "CC0-1.0"]
LICENSE_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "licenses")
# Font and other asset licenses kept in subdirectories of a crate.
NESTED_NOTICE = re.compile(r"(^|[-_.])(LICEN[CS]E|OFL|COPYING|NOTICE|COPYRIGHT)", re.IGNORECASE)


def shipped_packages():
    """Packages linked into the binary on any release target, with their targets."""
    packages = {}
    for target in TARGETS:
        metadata = json.loads(
            subprocess.run(
                ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
                check=True,
                capture_output=True,
            ).stdout
        )
        by_id = {package["id"]: package for package in metadata["packages"]}
        nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
        root = metadata["resolve"]["root"]
        seen, stack = set(), [root]
        while stack:
            current = stack.pop()
            if current in seen:
                continue
            seen.add(current)
            for dependency in nodes[current]["deps"]:
                # Build scripts and proc macros only run at build time, but their
                # output can end up in the binary; dev dependencies never do.
                if any(kind["kind"] != "dev" for kind in dependency["dep_kinds"]):
                    stack.append(dependency["pkg"])
        seen.discard(root)
        for package_id in seen:
            entry = packages.setdefault(package_id, (by_id[package_id], set()))
            entry[1].add(target)
    return list(packages.values())


def notice_files(package):
    directory = os.path.dirname(package["manifest_path"])
    files = []
    for name in sorted(os.listdir(directory)):
        path = os.path.join(directory, name)
        if os.path.isfile(path) and NOTICE_FILE.match(name):
            files.append(path)
    if package.get("license_file"):
        path = os.path.normpath(os.path.join(directory, package["license_file"]))
        if os.path.isfile(path) and path not in files:
            files.append(path)
    for root, _, names in os.walk(directory):
        if root == directory or os.sep + "target" in root:
            continue
        # Bundled fonts carry their licenses as text files next to them.
        has_fonts = any(name.lower().endswith((".ttf", ".otf")) for name in names)
        for name in sorted(names):
            path = os.path.join(root, name)
            notice = NESTED_NOTICE.search(name) and not name.endswith((".rs", ".toml"))
            font_text = has_fonts and name.lower().endswith(".txt")
            if (notice or font_text) and path not in files:
                files.append(path)
    return files


def fallback_text(package):
    """Standard license text for a crate without license files, or None."""
    offered = set(re.split(r"[\s()/]+|\bOR\b|\bAND\b|\bWITH\b", package.get("license") or ""))
    for license_id in FALLBACK_LICENSES:
        if license_id in offered:
            with open(os.path.join(LICENSE_DIR, f"{license_id}.txt"), encoding="utf-8") as handle:
                text = handle.read().strip()
            authors = ", ".join(package.get("authors") or []) or f"the {package['name']} authors"
            return (
                license_id,
                f"The crate ships no license file. Standard {license_id} text; copyright "
                f"holders as named in its Cargo.toml.\n\nCopyright (c) {authors}\n\n{text}",
            )
    return None


def main():
    output = sys.argv[1] if len(sys.argv) > 1 else "THIRD-PARTY-NOTICES.txt"
    packages = sorted(shipped_packages(), key=lambda entry: (entry[0]["name"], entry[0]["version"]))
    missing = []
    printed = {}
    parts = [
        "THIRD-PARTY NOTICES FOR rBlink\n"
        "==============================\n\n"
        "rBlink itself is licensed under 0BSD (see License.md). The release\n"
        "binaries contain the following third-party crates. Their license,\n"
        "copyright and notice files are reproduced below, unchanged, as shipped\n"
        "by each crate. Where a crate offers a choice of licenses, the texts of\n"
        "all offered licenses it ships are included.\n\n"
        "Generated by tools/third_party_notices.py from Cargo.lock.\n",
        "\nCRATES\n------\n",
    ]
    for package, targets in packages:
        scope = "all release targets" if len(targets) == len(TARGETS) else ", ".join(sorted(targets))
        parts.append(f"{package['name']} {package['version']}  ({package.get('license') or 'see files'}; {scope})\n")
    for package, _ in packages:
        files = notice_files(package)
        fallback = None if files else fallback_text(package)
        if not files and not fallback:
            missing.append(f"{package['name']} {package['version']} ({package.get('license')})")
            continue
        header = f"{package['name']} {package['version']}"
        parts.append(f"\n\n{'=' * 78}\n{header}\nLicense: {package.get('license') or 'see files'}\n")
        if package.get("repository"):
            parts.append(f"Source: {package['repository']}\n")
        if fallback:
            parts.append(f"\n--- {fallback[0]} (standard text) ---\n\n{fallback[1]}\n")
        directory = os.path.dirname(package["manifest_path"])
        for path in files:
            with open(path, encoding="utf-8", errors="replace") as handle:
                text = handle.read().strip()
            name = os.path.relpath(path, directory)
            # Identical texts (mostly the Apache-2.0 license) are printed once.
            if text in printed:
                parts.append(f"\n--- {name}: identical to {printed[text]} above ---\n")
            else:
                printed[text] = f"{header}, {name}"
                parts.append(f"\n--- {name} ---\n\n{text}\n")
    if missing:
        print("crates without license files or a known standard license:", file=sys.stderr)
        for entry in missing:
            print(f"  {entry}", file=sys.stderr)
        return 1
    with open(output, "w", encoding="utf-8") as handle:
        handle.write("".join(parts))
    fallbacks = sum(1 for package, _ in packages if not notice_files(package))
    print(f"{output}: {len(packages)} crates ({fallbacks} with standard license texts)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
