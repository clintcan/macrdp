"""Lint controller lookups and Apple strings tables on a macOS runner."""
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
GUI = ROOT / "gui/Sources/macrdptray"
PACKAGING = ROOT / "packaging/localizations"
LITERAL = r'"((?:[^"\\]|\\.)*)"'
LOOKUP = re.compile(r"\bL\(\s*" + LITERAL)
# Direct SwiftUI/AppKit text arguments, including our menu and dialog helpers.
# Dynamic values (devices, client data and diagnostics) are not translation keys.
UI = re.compile(
    r"(?:\b(?:Text|Label|Button|Toggle|Picker|Section|GroupBox|Menu|TextField|SecureField|"
    r"Link|help|accessibilityLabel|accessibilityHint|setAccessibilityLabel|setAccessibilityHelp|"
    r"item|row|say|label|navigationTitle|confirmationDialog|alert)\s*\(\s*(?:verbatim:\s*)?"
    r"|\b(?:title|withTitle|accessibilityDescription|placeholder|labelWithString):\s*"
    r"|\.(?:messageText|informativeText|title|toolTip|placeholderString|prompt|message)\s*=\s*)"
    + LITERAL
)
PLACEHOLDER = re.compile(r"%(?:%|@|d)")
errors = []


def read(path):
    result = subprocess.run(["plutil", "-convert", "json", "-o", "-", str(path)],
                            capture_output=True, text=True)
    if result.returncode:
        raise SystemExit(f"{path}: {result.stdout}{result.stderr}")
    values = json.loads(result.stdout)
    if not isinstance(values, dict):
        raise SystemExit(f"{path}: expected a strings table")
    keys = re.findall(r"^\s*" + LITERAL + r"\s*=", path.read_text(), re.M)
    if len(keys) != len(values):
        errors.append(f"{path}: duplicate key or missing quoted key at start of line")
    for key, value in values.items():
        if not isinstance(value, str) or not value.strip():
            errors.append(f"{path}: empty or invalid value for {key!r}")
    return values


def check(folder, table):
    base = read(folder / "en.lproj" / table)
    if not base:
        errors.append(f"{folder}: empty English {table}")
    for language in sorted(folder.glob("*.lproj")):
        path = language / table
        values = read(path) if path.exists() else {}
        for key, text in values.items():
            if key not in base:
                errors.append(f"{path}: unknown key {key!r}")
            elif PLACEHOLDER.findall(text) != PLACEHOLDER.findall(base[key]):
                errors.append(f"{path}: placeholder mismatch for {key!r}")
        count = len(base.keys() & values.keys())
        print(f"{folder.name}/{language.name}/{table}: {count}/{len(base)} "
              f"({count / max(len(base), 1):.1%})")
    return base


def controller():
    english = check(GUI / "Localizations", "Localizable.strings")
    used = set()
    for path in GUI.glob("*.swift"):
        source = path.read_text()
        used.update(json.loads(m[0][m[0].index('"'):]) for m in LOOKUP.finditer(source))
        for m in UI.finditer(source):
            text = m[1]
            if text in {"macrdp", "macrdp.app"} or not re.search(r"[^\W\d_]", re.sub(r"\\\([^)]*\)", "", text)):
                continue
            line = source.count("\n", 0, m.start()) + 1
            errors.append(f"{path.name}:{line}: use L() for {text!r}")
    for key in sorted(used - english.keys()):
        errors.append(f"missing English key {key!r}")
    for key in sorted(english.keys() - used):
        errors.append(f"unused English key {key!r}")
    for key, value in english.items():
        if PLACEHOLDER.findall(key) != PLACEHOLDER.findall(value):
            errors.append(f"English placeholder mismatch for {key!r}")


if __name__ == "__main__":
    controller()
    check(PACKAGING / "server", "Localizable.strings")
    for component in ("server", "camera"):
        check(PACKAGING / component, "InfoPlist.strings")
    if errors:
        raise SystemExit("\n".join(errors))
