# man/

This directory is Bruk's manual. Write everything here for one of two audiences:

- **People using Bruk**: what a feature does, where it is in the app, and how it behaves.
- **Developers working with Bruk's API**: how to write, test and ship a module.

It is not where internal knowledge goes. Architecture, crate layout, build tooling, platform
targets, CI, releases and other notes for people working on Bruk itself belong in `docs/`.

## Layout

- Each area of focus is a folder: `projects/`, `agents/`, `chats/`, `workflows/`, `costs/`,
  `modules/`, `troubleshooting/`, `about/`. An area's `README.md` introduces it and links its pages.
- `README.md` at the top indexes every area. Link a new area or page from it and from its area's
  `README.md`.
- One topic per page. When a page grows past its topic, split it and link the pieces.

## Writing

- Describe behaviour from the reader's side: the menus, settings and screens they use and what
  they see. Crates, types and code belong only in `modules/`, where readers write code against the
  API.
- Use relative links, and fix every link to a page you move or rename.
- Keep published heading IDs on their original passages. Bruk lowercases the heading,
  drops punctuation except hyphens and underscores, and turns spaces into hyphens.
  Two headings on one page cannot share an ID. Give a new or repeated heading a
  distinct ID such as `## Review {#final-review}` and link to it with `#final-review`.
  Keep any existing numeric suffix explicitly, for example `## Review {#review-1}`.
- When a change alters behaviour described here, update the page in the same change.
