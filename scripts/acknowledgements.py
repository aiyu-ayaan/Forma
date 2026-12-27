#!/usr/bin/env python3
"""Writes assets/acknowledgements.json: every library inside Forma with its licence and the text of it.

  python3 scripts/acknowledgements.py           after a change of the dependencies
  python3 scripts/acknowledgements.py --check   fails if the file is out of date
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).parent.parent
OUT = ROOT / "assets/acknowledgements.json"
TARGETS = ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"]
TEXTS = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense|ofl|ufl)([-_.].*)?$|(ofl|ufl|licen[cs]e)\.txt$", re.I)
# Inside Forma or its packages, but not a Rust library of Cargo.lock.
OTHERS = [
    {"name": "Rust standard library", "licence": "MIT OR Apache-2.0", "url": "https://github.com/rust-lang/rust"},
    {"name": "Android Emulator gRPC interface", "licence": "Apache-2.0",
     "url": "https://android.googlesource.com/platform/external/qemu"},
    # The runtime at the start of the AppImage, and what is linked into it.
    {"name": "AppImage runtime", "licence": "MIT", "url": "https://github.com/AppImage/type2-runtime", "file": "appimage-runtime"},
    {"name": "libfuse (AppImage runtime)", "licence": "LGPL-2.1", "url": "https://github.com/libfuse/libfuse", "file": "libfuse"},
    {"name": "squashfuse (AppImage runtime)", "licence": "BSD-2-Clause", "url": "https://github.com/vasi/squashfuse", "file": "squashfuse"},
    {"name": "Zstandard (AppImage runtime)", "licence": "BSD-3-Clause", "url": "https://github.com/facebook/zstd", "file": "zstd"},
    {"name": "musl (AppImage runtime)", "licence": "MIT", "url": "https://musl.libc.org", "file": "musl"},
]


def used(target):
    """Names of the libraries that end up in the program, without those that only help to build it."""
    tree = subprocess.run(
        ["cargo", "tree", "--locked", "-e", "normal,no-proc-macro", "--target", target, "--prefix", "none", "-f", "{p}"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout
    return {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}


def main():
    targets = [part for target in TARGETS for part in ("--filter-platform", target)]
    meta = json.loads(subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1", *targets],
                                     cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout)
    inside = set().union(*map(used, TARGETS))
    texts, items = [], []
    for o in OTHERS:
        file = o.pop("file", None)
        if file:
            texts.append((ROOT / f"assets/licences/{file}.txt").read_text("utf-8").strip())
        items.append(dict(o, texts=[len(texts) - 1] if file else []))
    for p in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        if p["name"] == "forma" or (p["name"], "v" + p["version"]) not in inside:
            continue
        folder = Path(p["manifest_path"]).parent
        found = []
        for file in sorted(folder.rglob("*")):
            if len(file.relative_to(folder).parts) <= 2 and TEXTS.search(file.name) and file.is_file():
                text = file.read_text("utf-8", "replace").replace("\r", "").strip()
                if text and text not in texts:
                    texts.append(text)
                if text and texts.index(text) not in found:
                    found.append(texts.index(text))
        licence = re.sub(r"\s*/\s*| +OR +", " OR ", p["license"] or "see its text")
        item = {"name": p["name"], "licence": licence, "url": p["repository"] or f"https://crates.io/crates/{p['name']}", "texts": found}
        same = next((i for i in items if i["name"] == item["name"]), None)
        if same:
            same["texts"] = sorted({*same["texts"], *found})
        else:
            items.append(item)
    apache = (ROOT / "LICENSE").read_text("utf-8").strip()
    if apache not in texts:
        texts.append(apache)
    for i in [i for i in items if not i["texts"]]:
        # Some libraries leave the text out. Then the one of their repository counts, or the standard text.
        other = next((o for o in items if o["texts"] and (o["url"] == i["url"] or o["licence"] == i["licence"] == "BSL-1.0")), None)
        i["texts"] = other["texts"] if other else [texts.index(apache)] if "Apache-2.0" in i["licence"] else []
    new = json.dumps({"items": items, "texts": texts}, ensure_ascii=False, indent=0) + "\n"
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text("utf-8") != new:
            sys.exit("assets/acknowledgements.json is out of date. Run python3 scripts/acknowledgements.py")
        return
    OUT.write_text(new, "utf-8")
    print(f"{len(items)} entries, {len(texts)} texts, {len(new) // 1024} KB")
    print("no text:", ", ".join(i["name"] for i in items if not i["texts"]))
    print("licences:", ", ".join(sorted({i["licence"] for i in items})))


main()
