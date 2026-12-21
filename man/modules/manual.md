# Help pages

A module can add a single page or a guide with a landing page and child pages to Bruk's
manual. People find it under **Modules** in [Documentation](../about/documentation.md),
search it with the rest of the manual and copy references to it. [bruk-help](../agents/bruk-help.md#module-guides)
serves the same pages to MCP clients.

Bruk reads the Markdown files from the installed package. It never starts the module to
show them, and it doesn't fetch images or other remote content. A guide is available as
soon as the module is installed, even before anyone reviews its access or turns it on.

## Declare a single page

Put the following object in your manifest's `contributions` field, alongside any other
contributions, and ship `docs/theme.md` in the package. The page's first heading is its title.

```json
{
  "manual": {
    "pages": [
      { "id": "theme", "path": "docs/theme.md" }
    ]
  }
}
```

A single page opens directly from the contents. The Rust API offers
`ModuleManifest::with_manual`, `ManualContribution::new` and `ManualPage::new` for the same
declaration. With the Rust SDK, import the page types from
`factory_module_sdk::api::manual`.

For a built-in module, embed the Markdown in the binary and return it from
`Module::manual_markdown` for the declared path. Bruk can read it before the module
starts. A standalone module only needs to include the file in its package.

```rust
fn manual_markdown(&self, path: &str) -> Option<&'static str> {
    match path {
        "docs/theme.md" => Some(include_str!("../docs/theme.md")),
        _ => None,
    }
}
```

## Declare a guide

List several pages for a guide. The first page is the landing page. The others are its
child pages, in the order you list them.

```json
{
  "manual": {
    "pages": [
      { "id": "overview", "path": "docs/overview.md" },
      { "id": "setup", "path": "docs/setup.md" },
      { "id": "filters", "path": "docs/filters/README.md" },
      { "id": "troubleshooting", "path": "docs/troubleshooting.md" }
    ]
  }
}
```

In `docs/overview.md`, link to the other pages with relative paths such as
`[Set up the tracker](setup.md)` or `[Saved filters](filters/README.md#saved-filters)`.
Link to Bruk's own pages with their references, such as
`[Managing modules](bruk://manual/modules/managing)`. For web links the reader explains that the destination is
outside the offline manual.

## Page IDs and references

Give each page an ID of 1 to 64 lowercase letters, digits, `-` or `_`, unique within the
module. Start with a letter or digit. Other modules can use the same IDs. Each path is relative to the package folder,
uses `/` and ends in `.md`. Paths can't leave the package or point at a link.

A page's reference is `bruk://module-manual/<module id>/<page id>`, and a heading adds
`#<heading id>`, as in `bruk://module-manual/acme.tracker/setup#token`. Heading IDs follow
the same rules as in Bruk's manual. Give a heading a stable ID with `{#token}`.
Keep page IDs and heading IDs when you update the module, so references people saved keep
working. If an update removes a page, Bruk says it's unavailable and offers a way back to
the manual.

## Checks

Bruk refuses a manifest whose pages have repeated IDs, unsafe paths or files other than
Markdown. When it reads a package, it also leaves out a guide if a page is
missing, larger than 128 KiB, not UTF-8, has no heading, repeats a heading ID or has a
broken link to another page in the guide. Bruk records the reason in its
[system log](../troubleshooting/logging.md). The rest of the manual and other modules'
guides keep working.
