# About Bruk

[Reading and searching the manual](documentation.md) explains how to find a topic offline and share a passage with an agent.

[Bruk and Bruk Dev](bruk-dev.md) explains which app opens your work and how to keep separate profiles.

## Update from Terminal

You can update Bruk without opening it. Quit Bruk first, then run this in Terminal:

```sh
/Applications/Bruk.app/Contents/MacOS/Bruk upgrade
```

Bruk checks for a newer release, verifies the download and installs it, then prints the version it
installed. If you already have the latest release, it prints your version and downloads nothing.
Bruk stays closed afterwards.

If Bruk is open, the command stops before downloading anything. Quit Bruk and run it again, or
choose **Bruk › Check for Updates…** to update in the app. Helpers your agents use, such as
`Bruk mcp`, can keep running. If an update can't be installed, the command says why and leaves
the Bruk you have in place.

[Bruk Dev](bruk-dev.md) can't update itself this way. Rebuild it from your checkout instead.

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

Open **Bruk › Licenses…** or type “sbom” in the command palette. Choose **CycloneDX JSON**
or **SPDX JSON** above the list, then click **Download SBOM…** and pick where to save the file.

| Format | Suggested filename | Terminal command |
| --- | --- | --- |
| CycloneDX 1.6 JSON (default) | `bruk.cdx.json` | `bruk sbom` or `bruk sbom --format cyclonedx` |
| SPDX 2.3 JSON | `bruk.spdx.json` | `bruk sbom --format spdx` |

The file lists the third-party Rust packages used to build this version of Bruk, including
packages needed only during the build. It gives each package’s version, licenses and checksum
and shows which packages depend on one another. It also lists the Rust standard library and
bundled fonts. Separately installed agents and modules have their own dependencies.

Both formats work offline. The Terminal commands print the same JSON the window saves for
that build. To save either file using the app’s executable, run the corresponding command.

```sh
/Applications/Bruk.app/Contents/MacOS/Bruk sbom > bruk.cdx.json
/Applications/Bruk.app/Contents/MacOS/Bruk sbom --format spdx > bruk.spdx.json
```
