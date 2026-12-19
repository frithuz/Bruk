# About Bruk

[Reading and searching the manual](documentation.md) explains how to find a topic offline and share a passage with an agent.

[Bruk and Bruk Dev](bruk-dev.md) explains which app opens your work and how to keep separate profiles.

## Licenses

Bruk includes fonts, Rust code and other works that other people made, each used under its
license. To read them, choose **Bruk › Licenses…**, or type "licenses" in the command palette (⌘K).

The list on the left has:

- **Fonts**: the Atkinson Hyperlegible fonts, which Bruk draws its interface and code in, under the
  SIL Open Font License.
- **Rust**: the Rust standard library, which every program written in Rust includes, with the
  notices of the crates it's built from.
- **Rust crates**: the licenses the crates Bruk is built with are used under, each with how many
  crates use it. A license many crates use, such as MIT, has a copy for each crate whose copyright
  differs, each under the names and versions of the crates that use it. A few crates don't include
  a copy of their license; theirs shows the license's standard text, and says so.
- **Embedded in crates**: the syntax definitions and themes Bruk highlights code with, each under
  the license of the project it comes from.

Select one to read it. With the keyboard, press Tab until you reach the list, then use Up and Down to
read different entries. Home and End jump to the first and last entries. Press Tab again to
move to the license text or Shift+Tab to return to the list from the text. You can select and
copy any of the notices.

The same notices print as text in Terminal, from the app's own program:

```sh
/Applications/Bruk.app/Contents/MacOS/Bruk license
```

The agents Bruk installs for you, such as Claude, Codex and Antigravity, aren't part of Bruk and
aren't listed here: each comes under its own terms.

## Software bill of materials (SBOM)

Choose **Bruk › Licenses…**, click **Download SBOM…** above the list and pick where to save
`bruk.cdx.json`. You can also type “sbom” in the command palette to find the Licenses window.

The file lists the third-party Rust packages used to build this version of Bruk, including
packages needed only during the build. It gives each package’s version, licenses and checksum
and shows which packages depend on one another. It also lists the Rust standard library and
bundled fonts. Separately installed agents and modules have their own dependencies.

`bruk sbom` prints the same CycloneDX JSON to standard output. To save it from Terminal
using the app's executable, run

```sh
/Applications/Bruk.app/Contents/MacOS/Bruk sbom > bruk.cdx.json
```
