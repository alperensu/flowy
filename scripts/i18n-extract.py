"""Flowy çeviri şablonunu çıkar, kataloglarla birleştir veya --check ile doğrula."""

import argparse
import json
import re
import sys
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
ESCAPE = re.compile(
    r'\\(?:u\{([0-9a-fA-F]{1,6})\}|u([0-9a-fA-F]{4})|x([0-9a-fA-F]{2})|\r?\n[ \t]*|(.))'
)
SIMPLE_ESCAPES = {
    '"': '"',
    "'": "'",
    "\\": "\\",
    "n": "\n",
    "r": "\r",
    "t": "\t",
    "0": "\0",
    "b": "\b",
    "f": "\f",
}
SLINT = re.compile(
    rf'@tr\s*\(\s*(?:(?P<context>{STRING})\s*=>\s*)?'
    rf'(?P<singular>{STRING})(?:\s*\|\s*(?P<plural>{STRING}))?'
)
RUST = re.compile(rf'\b(?:t|tf)\s*\(\s*(?P<singular>{STRING})')
RUST_PLURAL = re.compile(rf'\btn\s*\(\s*(?P<singular>{STRING})')
# `i18n::mark("...")`: dinamik çevrilen sabitler için yalnız işaret; `t` gibi çıkarılır.
RUST_MARK = re.compile(rf'(?<![\w.])(?:\w+::)*mark\s*\(\s*(?P<singular>{STRING})')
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


def unquote(literal):
    def replace(match):
        if match[1] is not None:
            return chr(int(match[1], 16))
        if match[2] is not None:
            return chr(int(match[2], 16))
        if match[3] is not None:
            return chr(int(match[3], 16))
        if match[4] is not None:
            if match[4] in SIMPLE_ESCAPES:
                return SIMPLE_ESCAPES[match[4]]
            raise ValueError(f"Desteklenmeyen kaçış dizisi: \\{match[4]}")
        return ""

    return ESCAPE.sub(replace, literal[1:-1])


def uncomment(source):
    return COMMENT_OR_STRING.sub(
        lambda m: m[0] if m[0].startswith('"')
        else re.sub(r"[^\n]", " ", m[0]), source
    )


def extract():
    messages = {}
    for files, pattern in [
        ((APP / "ui").rglob("*.slint"), SLINT),
        ((APP / "src").rglob("*.rs"), RUST),
        ((APP / "src").rglob("*.rs"), RUST_PLURAL),
        ((APP / "src").rglob("*.rs"), RUST_MARK),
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
                context = unquote(groups["context"]) if groups.get("context") else ""
                singular = unquote(groups["singular"]) if groups.get("singular") else ""
                plural = unquote(groups["plural"]) if groups.get("plural") else ""
                if pattern is RUST_PLURAL:
                    plural = singular
                if singular:
                    key = (context, singular)
                    relative = path.relative_to(ROOT).as_posix()
                    if key in messages:
                        existing_plural, refs = messages[key]
                        if existing_plural != plural:
                            raise ValueError(
                                f"{relative}: aynı ileti anahtarı farklı çoğul biçimiyle kullanılmış: "
                                f"{key!r} ({existing_plural!r} != {plural!r})"
                            )
                        if relative not in refs:
                            refs.append(relative)
                    else:
                        messages[key] = (plural, [relative])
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
                fields[last] = unquote(hit[2])
            elif last and line.startswith('"'):
                fields[last] += unquote(line)
        if fields.get("msgid"):
            key = (fields.get("msgctxt", ""), fields["msgid"])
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
    for key, (plural, refs) in messages.items():
        context, singular = key
        block = ["#: " + " ".join(refs)]
        if context:
            block.append("msgctxt " + dump(context))
        block.append("msgid " + dump(singular))
        if plural:
            block.append("msgid_plural " + dump(plural))
        old_entry = old.get(key, {})
        if old_entry.get("msgid_plural", "") != plural:
            old_entry = {}
        for i in range(count if plural else 1):
            field = f"msgstr[{i}]" if plural else "msgstr"
            translation = old_entry.get(field, "")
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
                all(
                    old.get(key, {}).get(field)
                    for field in (
                        [f"msgstr[{i}]" for i in range(RULES[lang][0])]
                        if plural
                        else ["msgstr"]
                    )
                )
                and old.get(key, {}).get("msgid_plural", "") == plural
                for key, (plural, _refs) in messages.items()
            )
            if args.check and lang == "en" and filled != len(messages):
                print(f"İngilizce kataloğu eksik: {filled}/{len(messages)}", file=sys.stderr)
                ok = False
        if args.stats and lang:
            print(f"{lang}: {filled}/{len(messages)}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
