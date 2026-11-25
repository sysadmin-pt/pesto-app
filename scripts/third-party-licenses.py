#!/usr/bin/env python3
"""Writes the licence texts of every crate linked into the macOS app to one file.

Usage: python3 -I scripts/third-party-licenses.py OUTPUT_FILE
Only normal dependencies for aarch64-apple-darwin are included: build scripts, proc macros
and dev dependencies are not shipped. Fails if a crate's licence is not on the allow list.
"""
import json
import pathlib
import subprocess
import sys

TARGET = "aarch64-apple-darwin"
# Permissive licences compatible with shipping inside an MIT app.
ALLOWED = {
    "MIT", "MIT-0", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause",
    "BSD-3-Clause", "ISC", "Zlib", "Unlicense", "CC0-1.0", "BSL-1.0", "Unicode-3.0",
    "Unicode-DFS-2016", "CDLA-Permissive-2.0", "OpenSSL", "0BSD",
    # egui's bundled fonts: both allow embedding in software when the licence text ships.
    "OFL-1.1", "Ubuntu-font-1.0",
}
LICENCE_PREFIXES = ("license", "licence", "copying", "notice", "copyright")


def terms(expression):
    """SPDX identifiers in an expression; `A/B` is the old spelling of `A OR B`."""
    text = expression.replace("/", " OR ").replace("(", " ").replace(")", " ")
    text = text.replace(" WITH LLVM-exception", "_WITH_LLVM")
    words = [w for w in text.split() if w not in ("OR", "AND")]
    return {w.replace("_WITH_LLVM", " WITH LLVM-exception") for w in words}


def acceptable(expression):
    # Every alternative is checked, so an `OR` with a copyleft option also needs review.
    return bool(expression) and terms(expression) <= ALLOWED


def folder(package):
    return pathlib.Path(package["manifest_path"]).parent


def licence_files(root):
    """Licence files at the crate root and one level down (egui keeps its fonts' in `fonts/`)."""
    names = ("license", "licence", "copying", "notice", "copyright", "ofl", "ufl")
    found = []
    for f in sorted(root.iterdir()):
        if f.is_file() and f.name.lower().startswith(LICENCE_PREFIXES):
            found.append(f)
        elif f.is_dir() and f.name not in ("src", "tests", "benches", "examples", "target"):
            found += [g for g in sorted(f.iterdir())
                      if g.is_file() and g.suffix in (".txt", ".md", "")
                      and any(n in g.name.lower() for n in names)]
    return found


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    out = pathlib.Path(sys.argv[1])
    tree = subprocess.run(
        ["cargo", "tree", "--locked", "--target", TARGET, "-e", "normal", "--prefix", "none",
         "--format", "{p}"],
        check=True, capture_output=True, text=True,
    ).stdout
    shipped = set()
    for line in tree.splitlines():
        parts = line.replace(" (*)", "").split()
        if len(parts) >= 2:
            shipped.add((parts[0], parts[1].lstrip("v")))
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1",
         "--filter-platform", TARGET],
        check=True, capture_output=True, text=True,
    ).stdout)
    root = meta["resolve"]["root"]
    packages = sorted(
        (p for p in meta["packages"]
         if (p["name"], p["version"]) in shipped and p["id"] != root),
        key=lambda p: (p["name"], p["version"]),
    )
    sections, refused, missing = [], [], []
    for p in packages:
        expression = p.get("license") or ""
        if not acceptable(expression):
            refused.append(f"{p['name']} {p['version']}: {expression or 'no licence field'}")
            continue
        texts = [f"--- {f.relative_to(folder(p))} ---\n{f.read_text(errors='replace').strip()}\n"
                 for f in licence_files(folder(p))]
        if not texts:
            # Many workspace crates (egui, objc2) keep their licence files only in the repository.
            if not terms(expression) & {"MIT", "Apache-2.0"}:
                refused.append(f"{p['name']} {p['version']}: no licence file for {expression}")
            missing.append(p)
            texts.append("The crate ships no licence file; the standard text of the licence it "
                         "names is in the appendix.\n")
        who = ", ".join(p.get("authors") or []) or "the authors"
        sections.append(f"=== {p['name']} {p['version']} ({expression}) ===\n"
                        f"Copyright (c) {who}. {p.get('repository') or ''}\n" + "\n".join(texts))
    if refused:
        sys.exit("Licences that need review before shipping:\n  " + "\n  ".join(refused))
    appendix = []
    if missing:
        # Every crate without a file offers MIT or Apache-2.0; serde ships both standard texts.
        serde = next(p for p in packages if p["name"] == "serde")
        for name in ("LICENSE-MIT", "LICENSE-APACHE"):
            text = (folder(serde) / name).read_text(errors="replace").strip()
            appendix.append(f"=== Standard text: {name[8:]} ===\n{text}\n")
    out.write_text(
        "Third-party software linked into Pesto, with its licence texts.\n\n"
        + "\n".join(sections + appendix)
    )
    print(f"{len(sections)} crates -> {out}")


if __name__ == "__main__":
    main()
