"""Flowy çeviri şablonunu çıkar, kataloglarla birleştir veya --check ile doğrula."""

import argparse
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "crates/flowy-app"
LANG = APP / "lang"
RULES = {
    "tr": (1, "0"),
    "en": (2, "n != 1"),
    "es": (2, "n != 1"),
    "de": (2, "n != 1"),
    "pt-BR": (2, "n > 1"),
    "fr": (2, "n > 1"),
    "ru": (3, "n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2"),
    "ja": (1, "0"),
}
STRING = r'"(?:\\.|[^"\\])*"'
SLINT = re.compile(
    rf'@tr\s*\(\s*(?:(?P<context>{STRING})\s*=>\s*)?'
    rf'(?P<singular>{STRING})(?:\s*\|\s*(?P<plural>{STRING}))?'
)
RUST = re.compile(rf'\b(?:t|tf)\s*\(\s*(?P<singular>{STRING})')
RUST_PLURAL = re.compile(rf'\btn\s*\(\s*(?P<singular>{STRING})')
CORE_TOAST = re.compile(rf'\.toast\(\s*(?P<singular>{STRING})')
UI_CONSTANT = re.compile(
    rf'\bconst (?:SHELF_\w+|PORTABLE_TEXT|READY_ERROR|LIBRARY_REQUIRED|'
    rf'AUTH_REQUIRED|AUTH_ERROR|FALLBACK_TOAST|RESTART_\w+_TOAST|NOT_DETECTED|'
    rf'OFFLINE_(?:YT|SPOTIFY|SKIP_MESSAGE)|SPOTIFY_CAP_WARNING|NO_TRACKS_COPIED|CREATE_FAILED)'
    rf'\s*:\s*&str\s*=\s*(?P<singular>{STRING})'
)
SETTING_LABEL = re.compile(rf'\be\(\s*{STRING}\s*,\s*\d+\s*,\s*(?P<singular>{STRING})')
COMMENT_OR_STRING = re.compile(rf'//[^\n]*|/\*.*?\*/|{STRING}', re.S)


def dump(value):
    return json.dumps(value, ensure_ascii=False)


def uncomment(source):
    return COMMENT_OR_STRING.sub(
        lambda m: m[0] if m[0].startswith('"')
        else re.sub(r"[^\n]", " ", m[0]), source
    )


def extract():
    messages = defaultdict(list)
    for files, pattern in [
        ((APP / "ui").rglob("*.slint"), SLINT),
        ((APP / "src").rglob("*.rs"), RUST),
        ((APP / "src").rglob("*.rs"), RUST_PLURAL),
        ((APP / "src").rglob("*.rs"), UI_CONSTANT),
        ((ROOT / "crates/flowy-core/src").rglob("*.rs"), CORE_TOAST),
        ((ROOT / "crates/flowy-core/src").rglob("*.rs"), UI_CONSTANT),
        ([APP / "src/prefs.rs"], SETTING_LABEL),
    ]:
        for path in sorted(files):
            # Rust'ta birim testleri dosyanın sonunda yer alır.
            source = uncomment(path.read_text(encoding="utf-8").split("#[cfg(test)]\nmod ")[0])
            for match in pattern.finditer(source):
                groups = match.groupdict()
                key = tuple(
                    json.loads(groups[name]) if groups.get(name) else ""
                    for name in ("context", "singular", "plural")
                )
                if pattern is RUST_PLURAL:
                    key = (key[0], key[1], key[1])
                if key[1]:
                    relative = path.relative_to(ROOT).as_posix()
                    if relative not in messages[key]:
                        messages[key].append(relative)
    return dict(sorted(messages.items()))


def load(path):
    if not path.exists():
        return {}
    entries = {}
    for block in re.split(r"\n\s*\n", path.read_text(encoding="utf-8")):
        fields = {}
        last = None
        for line in block.splitlines():
            if hit := re.fullmatch(r'(msg(?:ctxt|id(?:_plural)?|str(?:\[\d+\])?))\s+(' + STRING + ")", line):
                last = hit[1]
                fields[last] = json.loads(hit[2])
            elif last and line.startswith('"'):
                fields[last] += json.loads(line)
        if fields.get("msgid"):
            key = (fields.get("msgctxt", ""), fields["msgid"], fields.get("msgid_plural", ""))
            if key in entries:
                raise ValueError(f"{path}: yinelenen ileti {key!r}")
            entries[key] = fields
    return entries


def render(messages, old, lang):
    count, rule = RULES.get(lang, RULES["en"])
    header = [
        'msgid ""',
        'msgstr ""',
        dump("Project-Id-Version: Flowy\n"),
        dump("Content-Type: text/plain; charset=UTF-8\n"),
    ]
    if lang:
        header += [dump(f"Language: {lang}\n"), dump(f"Plural-Forms: nplurals={count}; plural={rule};\n")]
    blocks = [header]
    for key, refs in messages.items():
        context, singular, plural = key
        block = ["#: " + " ".join(refs)]
        if context:
            block.append("msgctxt " + dump(context))
        block.append("msgid " + dump(singular))
        if plural:
            block.append("msgid_plural " + dump(plural))
        for i in range(count if plural else 1):
            field = f"msgstr[{i}]" if plural else "msgstr"
            translation = old.get(key, {}).get(field, "")
            if lang == "tr":
                translation = plural if i else singular
            placeholders = r"\{\w+\}"
            if translation and set(re.findall(placeholders, translation)) != set(re.findall(placeholders, plural if i else singular)):
                raise ValueError(f"{lang}: yer tutucular değişmiş: {singular!r}")
            block.append(field + " " + dump(translation))
        blocks.append(block)
    return "\n\n".join("\n".join(block) for block in blocks) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="kaynakla katalog arasındaki farklarda hata ver")
    parser.add_argument("--stats", action="store_true", help="dil başına çeviri sayısını yaz")
    args = parser.parse_args()
    messages = extract()
    ok = True
    for lang in ["", *RULES]:
        path = LANG / (f"{lang}/LC_MESSAGES/flowy-app.po" if lang else "flowy.pot")
        old = load(path)
        expected = render(messages, old, lang)
        if args.check:
            if not path.exists() or path.read_text(encoding="utf-8") != expected:
                print(f"{path.relative_to(ROOT)}: katalog güncel değil", file=sys.stderr)
                ok = False
        elif not args.stats:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(expected, encoding="utf-8", newline="\n")
        if lang and (args.stats or args.check and lang == "en"):
            filled = sum(
                all(old.get(key, {}).get(field) for field in (
                    [f"msgstr[{i}]" for i in range(RULES[lang][0])] if key[2] else ["msgstr"]
                ))
                for key in messages
            )
            if args.check and lang == "en" and filled != len(messages):
                print(f"İngilizce kataloğu eksik: {filled}/{len(messages)}", file=sys.stderr)
                ok = False
        if args.stats and lang:
            print(f"{lang}: {filled}/{len(messages)}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
