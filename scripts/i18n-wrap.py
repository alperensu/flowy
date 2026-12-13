"""Flowy Slint metinlerini işaretle. Birleştirmeden sonra yeniden çalıştırılabilir."""

import argparse
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
UI = ROOT / "crates/flowy-app/ui"
TOKEN = re.compile(r'//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|@tr\b|.', re.S)
NON_UI = {
    "Segoe UI Variable Display", "Segoe UI Variable Text", "Yu Gothic UI", "Meiryo",
    "Türkçe", "English", "Español", "Deutsch", "Português (Brasil)", "Français",
    "Русский", "日本語",
    "E", "pin-", "row-", "queue-row-", "side-", "side-gap-",
}


def is_message(literal, prefix):
    value = literal[1:-1]
    return (
        value not in NON_UI
        and not re.fullmatch(r"[A-Z0-9]", value)
        and not re.match(r"M\s*\d", value)
        and any(c.isalpha() for c in value.replace(r"\n", "").replace(r"\t", ""))
        and not re.fullmatch(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*", value)
        and not value.endswith((".slint", ".svg", ".png", ".ttf", ".otf"))
        and not value.startswith(("http://", "https://"))
        and not re.search(r"(?:sid\s*:|shown\(|==|!=|keys\s*:)\s*$", prefix)
    )


def wrap(source):
    parts = []
    translating = False
    depth = 0
    for token in TOKEN.finditer(source):
        value = token[0]
        if value == "@tr":
            translating = True
        elif translating and value == "(":
            depth += 1
        elif translating and value == ")":
            depth -= 1
            translating = depth > 0
        elif not translating and value.startswith('"'):
            prefix = source[max(0, token.start() - 50):token.start()]
            if is_message(value, prefix):
                args = re.findall(r"\\\{([^{}]+)\}", value)
                for index, arg in enumerate(args):
                    value = value.replace(r"\{" + arg + "}", "{" + str(index) + "}", 1)
                arguments = "".join(f", {arg}" for arg in args)
                value = f"@tr({value}{arguments})"
        parts.append(value)
    return "".join(parts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", nargs="*", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    changed = []
    for path in args.paths or sorted(UI.rglob("*.slint")):
        if path.name.endswith("_harness.slint"):
            continue
        data = path.read_bytes()
        wrapped = wrap(data.decode("utf-8")).encode("utf-8")
        if wrapped != data:
            changed.append(path)
            if not args.check:
                path.write_bytes(wrapped)
    if args.check and changed:
        parser.exit(1, "\n".join(str(path) for path in changed) + "\n")


if __name__ == "__main__":
    main()
