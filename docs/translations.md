# Contributing translations

Each language is maintained by its contributors. Partial translations are welcome.
Missing strings appear in English. macOS chooses the language of system prompts.

## Controller

Add a folder such as `gui/Sources/macrdptray/Localizations/fr.lproj` with a UTF-8
`Localizable.strings` file. Use a BCP 47 language tag with hyphens. The controller
discovers these folders and uses each language's own name in the menu. No Swift
changes are needed to add a language. For example, a French file can start with

```text
"Display" = "Affichage";
"Version %@" = "Version %@";
```

Use `L("English text")` in the UI and add the same key to
`en.lproj/Localizable.strings`. Put one quoted key and value per line, ending
with a semicolon. Translate only the value. Keep placeholders such as `%@` and
`%d` in their original order. Omit untranslated entries.

## Server and camera

For local notifications add `packaging/localizations/server/fr.lproj/Localizable.strings`.
Use the matching English table as the template. Keep the keys unchanged.
Privacy descriptions go in `InfoPlist.strings` under the corresponding language
folder in `packaging/localizations/server` or `packaging/localizations/camera`.
These tables are optional when adding a controller language.

## Checks

Run `python3 scripts/check-translations.py` on macOS. CI checks table syntax,
English keys, placeholders and direct text literals in common UI calls. It
reports coverage for each table. Check the rendered guide and settings for
clipping and confirm that switching languages preserves unsaved changes.
