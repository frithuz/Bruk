# Color themes

An enabled module can offer several themes in **Settings › Appearance › Color theme**.
Each theme has a light and a dark palette. People can follow macOS or choose either
appearance independently of the theme.

## Declare a theme

Use [module API 0.10](compatibility.md#module-api-010) or later. Put the following
object in your manifest's `contributions` field, alongside any other contributions.
The [Rust API](../../crates/factory-module-api/src/themes.rs) offers
`ModuleManifest::with_theme` and `ThemeContribution::new` for the same declaration.

```json
{
  "themes": [
    {
      "id": "paper",
      "title": "Paper",
      "light": {
        "background": "#F7F3EC",
        "surface": "#FFFCF6",
        "sidebar": "#EEE8DE",
        "foreground": "#302B24"
      },
      "dark": {
        "background": "#211E1A",
        "surface": "#2D2924",
        "sidebar": "#26221E",
        "foreground": "#F7F3EC"
      }
    }
  ]
}
```

Give each theme a unique [ID](manifest.md) within the module and a single-line title
of 1 to 80 characters. Keep the ID stable when renaming a theme. Bruk saves the choice
as `<module id>/<theme id>` and shows the title alongside the module name.

Use opaque sRGB colors in `#RRGGBB` format. Choose a `foreground` that reads well on
the window `background`, the `surface` of cards and controls, and the `sidebar`.
Bruk derives text shades, borders, hover and focus states, and keeps system colors
for success, warnings and errors.

Omit `accent` to follow the user's macOS accent color. To supply your own, add a color
such as `"accent": "#5147CB"` to either or both palettes. Bruk adjusts label contrast
and chooses light or dark text for filled selections.

## Validate a theme

Check a draft before building or installing the module. Run the command from the folder
containing `module.json`.

```sh
bruk=/Applications/Bruk.app/Contents/MacOS/Bruk
"$bruk" theme validate module.json
"$bruk" theme validate --wcag aaa --format=json module.json
```

Pass a file, a directory containing `module.json`, or `-` to read standard input.
You can also check just the manifest, the `{"themes":[…]}` block above or a single
theme object. Fragments use the current module API unless the manifest specifies a
version. The command reads up to 8 MiB and never runs the module.

The exit status is 0 for a valid declaration, 1 for a format error and 2 for a usage
or I/O error. Contrast warnings leave the status unchanged. The default is
`--format=text`. Use `--format=json` for a report like the one from
[Bruk's MCP tool](../agents/bruk-help.md#checking-color-themes).

Both appearances are checked. Bruk compares `foreground` with `background`, `surface`
and `sidebar`. For an explicit `accent`, Bruk also checks the black or white label
on a filled selection and the accent itself as a selection indicator on each surface.
The default [WCAG AA](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html)
minimum for normal text is 4.5:1. Use `--wcag aaa` to raise it to
[7:1](https://www.w3.org/WAI/WCAG22/Understanding/contrast-enhanced.html).
[Non-text indicators](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html)
need 3:1 at either level.

Treat these as checks on the supplied colors. Bruk adjusts labels at runtime, and
system accents and derived states can vary. Review the rendered theme in both
appearances before shipping.

## Try the example

The [Studio package](../../examples/native-module/themes/module.json) offers Paper,
which follows the system accent, and Indigo, which supplies its own. Its
[executable](../../examples/native-module/examples/themes.rs) reads the declaration
at build time. A theme needs no additional capability or handler.

From the checkout, build and check a copy in a fresh directory.

```sh
output=$(mktemp -d)
python3 examples/native-module/package.py "$output" --example themes
pnpm module:check "$output/acme.themes"
```

[Install the resulting ZIP](managing.md#installing-a-local-module), enable Studio and
try both themes in Settings › Appearance. To make your own, change the module ID,
name and themes in the manifest, then rebuild the executable and package together.
