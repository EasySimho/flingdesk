#!/usr/bin/env python3
"""Writes THIRD-PARTY.txt: the libraries inside the two programs and their licenses."""
import collections, json, pathlib, subprocess

libs = {}
for target in ("aarch64-apple-darwin", "x86_64-pc-windows-gnu"):
    m = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version=1", "--locked", f"--filter-platform={target}"]))
    nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
    todo, seen = [m["resolve"]["root"]], set()
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    libs |= {p["id"]: p for p in m["packages"] if p["id"] in seen and p["id"] != m["resolve"]["root"]}

texts = collections.defaultdict(list)
out = ["Flingdesk includes these libraries.\n"]
for p in sorted(libs.values(), key=lambda p: p["name"]):
    out.append(f'{p["name"]} {p["version"]}  ({p["license"]})  {p["repository"] or ""}')
    folder = pathlib.Path(p["manifest_path"]).parent
    for f in sorted(folder.iterdir()):
        if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")):
            texts[f.read_text(errors="replace").strip()].append(p["name"])
for text, names in texts.items():
    out.append(f'\n{"=" * 80}\n{", ".join(sorted(set(names)))}\n{"=" * 80}\n\n{text}')
pathlib.Path(__file__).parent.parent.joinpath("THIRD-PARTY.txt").write_text("\n".join(out) + "\n")
print(len(libs), "libraries", len(texts), "texts")
