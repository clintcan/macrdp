"""Catch missing, duplicate and unused controller translations before packaging."""

import re
from collections import Counter
from pathlib import Path

root = Path(__file__).resolve().parents[1] / "gui" / "Sources" / "macrdptray"
keys = Counter()
lookups = set()
literal = r'"((?:[^"\\]|\\.)+)"'
for path in root.glob("*.swift"):
    source = path.read_text(encoding="utf-8")
    if path.name.endswith("Strings.swift"):
        keys.update(re.findall(literal + r"\s*:\s*Translation\(", source))
    else:
        lookups.update(re.findall(r"\bL\(\s*" + literal, source))

issues = {
    "missing": lookups.difference(keys),
    "unused": keys.keys() - lookups,
    "duplicate": {key for key, count in keys.items() if count != 1},
}
for description, items in issues.items():
    for item in sorted(items):
        print(f"{description} translation: {item}")
if any(issues.values()) or not keys:
    raise SystemExit(1)
print(f"Checked all {len(keys)} controller translation keys.")
