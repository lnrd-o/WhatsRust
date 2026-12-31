"""Writes the license texts of every library inside the exe.

Usage: cargo metadata --format-version 1 --filter-platform x86_64-pc-windows-msvc
           | python tools/third_party_licenses.py > THIRD-PARTY-LICENSES.txt
"""
import json
import pathlib
import re
import sys

sys.stdin.reconfigure(encoding="utf-8")
sys.stdout.reconfigure(encoding="utf-8", newline="\n")
data = json.load(sys.stdin)
nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
members = set(data["workspace_members"])
shipped, waiting = set(), list(members)
while waiting:
    package = waiting.pop()
    if package in shipped:
        continue
    shipped.add(package)
    for dep in nodes[package]["deps"]:
        # Build and test tools are not part of the exe.
        if any(kind["kind"] is None for kind in dep["dep_kinds"]):
            waiting.append(dep["pkg"])

texts, missing = {}, []
wanted = re.compile(r"^(licen[sc]e|copying|copyright|notice|unlicense)", re.I)
for package in sorted(data["packages"], key=lambda p: (p["name"], p["version"])):
    if package["id"] not in shipped - members:
        continue
    label = f'{package["name"]} {package["version"]} ({package["license"]})'
    folder = pathlib.Path(package["manifest_path"]).parent
    files = [f for f in sorted(folder.iterdir()) if f.is_file() and wanted.match(f.name)]
    files += sorted(f for f in folder.glob("LICENSES/*") if f.is_file())
    if not files:
        missing.append(f'{label} {package["repository"] or ""}')
    for file in files:
        text = file.read_text(encoding="utf-8", errors="replace").strip()
        texts.setdefault(text, []).append(label)

print("WhatsRust contains the libraries below, each under its own license.")
print("Slint is used under the Slint Royalty-free license 2.0.\n")
print("Libraries whose package has no license file. The license named applies:\n")
print("\n".join(missing))
for text, labels in texts.items():
    print("\n" + "=" * 78 + "\n" + "\n".join(labels) + "\n" + "-" * 78 + "\n" + text)
