#!/usr/bin/env python3
"""Prints the licenses of the libraries built into Covo."""

import json
import pathlib
import subprocess
import sys

metadata = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version=1", "--locked",
     "--filter-platform=x86_64-unknown-linux-gnu"]))
print("Covo includes the following libraries, under their own licenses.")
print("It also includes parts of the Rust standard library, MIT OR Apache-2.0:")
print("https://github.com/rust-lang/rust/blob/master/COPYRIGHT")

texts = {}
for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
    if package["name"] == "covo":
        continue
    folder = pathlib.Path(package["manifest_path"]).parent
    print(f"\n{package['name']} {package['version']}: {package['license']}")
    if package["repository"]:
        print(f"  {package['repository']}")
    files = [f for f in sorted(folder.iterdir()) if f.is_file()
             and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE"))]
    if not files:
        print(f"no license file: {package['name']}", file=sys.stderr)
    for file in files:
        text = file.read_text(errors="replace").strip()
        texts.setdefault(text, []).append(f"{package['name']} {package['version']}")
for text, users in texts.items():
    print("\n" + "=" * 80 + "\n" + ", ".join(users) + "\n" + "-" * 80 + "\n" + text)
