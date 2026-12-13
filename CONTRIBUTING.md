# Contributing to Flowy

Thanks for your interest. Bug reports, ideas, documentation fixes, translations and pull requests are all welcome.

## Before you start

- For a bug, open an issue with the Flowy version (Settings > About), your Windows version and the steps to reproduce it.
- For a larger change or a new feature, open an issue first so we can agree on the direction before you spend time on it.
- Flowy is licensed under GPL-3.0-or-later. By sending a change you agree that it is released under the same license.

## Build and test

You need Rust (stable, MSVC toolchain) and Visual Studio Build Tools (C++ workload). Flowy targets Windows.

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Use a temporary data folder while you try things by hand, so your real library is not touched:

```
FLOWY_DATA_DIR=<folder>
```

CI (`.github/workflows/ci.yml`) runs these checks, so please run them before you open a pull request:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Keep changes focused: one topic per pull request, with tests where the code can be tested.

## Translations

### README translations

The English `README.md` is the primary one. The other languages live in `README.tr.md` and `docs/i18n/README.<code>.md`. To add or fix one, keep the same section structure, keep code blocks, links, badges and file paths unchanged, and write natural text rather than a word-for-word translation. Add the language to the switcher line at the top of every README.

### Adding a UI translation

The app interface is currently written in Turkish only. The texts are written directly in the Slint files (`crates/flowy-app/ui/`) and in some Rust files (`crates/flowy-app/src/`), for example the settings list in `crates/flowy-app/src/prefs.rs`. There is no translation system yet, so a new UI language needs a small groundwork step first:

1. Open an issue named after the language you want to add, so the work is not duplicated.
2. Slint can mark strings for translation with `@tr("...")` and load gettext catalogs. The first step is to move the Turkish texts of one page or component to `@tr()` calls and to make the Rust-side texts go through the same catalog. Send that as its own small pull request.
3. Extract the strings into a `.pot` template, add a `.po` file for your language and check that the build still works.
4. Run the app with your language and check every page you translated at a narrow and a wide window width, because translated text can be longer than the Turkish original.

If you are unsure how to start, say so in the issue; a partial first pass is fine.

## Privacy rules for code changes

Flowy promises no account, no analytics and no telemetry. A change must not send new data anywhere, add a tracking identifier or store secrets in plain files. Network hosts are on allow lists in the code; keep it that way. If a feature really needs a new network call, explain it in the pull request and update the Privacy section of the README in every language.
