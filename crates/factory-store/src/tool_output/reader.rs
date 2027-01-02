//! Read the redacted result one bounded page at a time. Never keep
//! the profile lock while splitting text or building clipboard data.
use super::database;
use crate::jobs::spawn_blocking_task;
use factory_workflows::{
    output::{Cursor, Page, State, Stream},
    transcript::EntryId,
};
use std::collections::BTreeMap;

mod plain;
use plain::Plain;

#[derive(Clone, Default)]
pub struct Position {
    cursor: Option<Cursor>,
    stream: Option<Stream>,
    plain: BTreeMap<Stream, Plain>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Block {
    pub stream: Stream,
    pub heading: bool,
    pub wide: bool,
    pub text: String,
}
pub struct Batch {
    pub state: State,
    pub blocks: Vec<Block>,
    pub more: Option<Position>,
}

impl Position {
    fn format(mut self, page: Page) -> Batch {
        let mut blocks = Vec::new();
        for part in page.parts {
            let stream = part.stream;
            let clean = self.plain.entry(stream).or_default().strip(&part.text);
            let mut text = clean.as_str();
            // Keep ordinary log rows together, and break up very
            // long lines on a Unicode boundary. The clipboard always
            // reads the original text without these visual breaks.
            while !text.is_empty() {
                let mut length = 0;
                let mut wide = false;
                for line in text.split_inclusive('\n').take(14) {
                    if length + line.len() > 2048 {
                        break;
                    }
                    if line.len() > 512 || line.split_whitespace().any(|w| w.len() > 42) {
                        if length == 0 {
                            length = line.len();
                            wide = true;
                        }
                        break;
                    }
                    length += line.len();
                }
                if length == 0 {
                    length = text.floor_char_boundary(2048);
                    wide = true;
                }
                let (item, remaining) = text.split_at(length);
                blocks.push(Block {
                    stream,
                    heading: self.stream != Some(stream),
                    wide,
                    text: item.to_owned(),
                });
                self.stream = Some(stream);
                text = remaining;
            }
        }
        self.cursor = page.next;
        Batch {
            state: page.state,
            blocks,
            more: page.next.map(|_| self),
        }
    }
}

pub fn plain_text(value: &str) -> String {
    Plain::default().strip(value)
}

fn sample(run: &str, entry: EntryId) -> Page {
    crate::runs::view::run_views().with_untracked(|v| {
        v.demo_history
            .get(run)
            .and_then(|h| h.results.get(&entry))
            .cloned()
            .unwrap_or_else(|| Page::empty(State::Unavailable))
    })
}

pub async fn read(run: String, entry: EntryId, position: Position) -> Batch {
    if crate::demo_mode() {
        return position.format(sample(&run, entry));
    }
    let failed = || Position::default().format(Page::empty(State::Unreadable));
    let Some(db) = database() else {
        return Position::default().format(Page::empty(State::Unavailable));
    };
    spawn_blocking_task(move || {
        let page = {
            let Ok(db) = db.lock() else { return failed() };
            match db.project_for_run(&run) {
                Ok(Some(project)) => db.tool_output(project, &run, entry, position.cursor),
                Ok(None) => Page::empty(State::Unavailable),
                Err(_) => Page::empty(State::Unreadable),
            }
        };
        position.format(page)
    })
    .await
    .unwrap_or_else(|_| failed())
}

pub struct CopyText {
    pub text: String,
    pub partial: bool,
}

/// Re-read, including offscreen blocks. Never silently copy a prefix
/// when another process replaces, scrubs or removes the rest.
pub async fn copy(run: String, entry: EntryId, command: bool) -> Result<CopyText, State> {
    if crate::demo_mode() {
        return collect(command, |_| Ok(sample(&run, entry)));
    }
    let db = database().ok_or(State::Unavailable)?;
    spawn_blocking_task(move || {
        let project = db
            .lock()
            .map_err(|_| State::Unreadable)?
            .project_for_run(&run)
            .map_err(|_| State::Unreadable)?
            .ok_or(State::Unavailable)?;
        collect(command, |cursor| {
            Ok(db
                .lock()
                .map_err(|_| State::Unreadable)?
                .tool_output(project, &run, entry, cursor))
        })
    })
    .await
    .map_err(|_| State::Unreadable)?
}

fn collect(
    command: bool,
    mut read: impl FnMut(Option<Cursor>) -> Result<Page, State>,
) -> Result<CopyText, State> {
    let mut cursor = None;
    let mut text = String::new();
    let mut streams = BTreeMap::<Stream, Plain>::new();
    loop {
        let page = read(cursor)?;
        match page.state {
            State::Complete | State::Incomplete | State::Empty => {}
            reason => return Err(reason),
        }
        for part in page.parts {
            if part.stream == Stream::Folder || command != (part.stream == Stream::Target) {
                continue;
            }
            let clean = streams.entry(part.stream).or_default().strip(&part.text);
            text.try_reserve(clean.len())
                .map_err(|_| State::Unreadable)?;
            text.push_str(&clean);
        }
        cursor = page.next;
        if cursor.is_none() {
            if text.is_empty() {
                return Err(match page.state {
                    _ if command => State::Unavailable,
                    State::Complete => State::Empty,
                    state => state,
                });
            }
            return Ok(CopyText {
                text,
                partial: page.state == State::Incomplete,
            });
        }
    }
}

pub async fn copy_message(value: std::sync::Arc<String>) -> Option<CopyText> {
    spawn_blocking_task(move || CopyText {
        text: plain_text(&value),
        partial: false,
    })
    .await
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_workflows::output::Part;

    #[test]
    fn escape_codes_can_span_pages_but_cannot_cross_streams() {
        let part = |stream, text: &str| Part {
            stream,
            generation: 0,
            sequence: 1,
            text: text.to_owned(),
        };
        let first = Position::default().format(Page {
            state: State::Complete,
            parts: vec![part(Stream::Stdout, "before\x1b[3")],
            next: Some(Cursor {
                version: 1,
                observed: 1,
                after: 1,
                returned: 1,
            }),
        });
        let next = first.more.unwrap().format(Page {
            state: State::Complete,
            parts: vec![
                part(Stream::Stderr, "other\n"),
                part(Stream::Stdout, "1mred\x1b[0m\x1b]0;title\u{7}after"),
            ],
            next: None,
        });
        assert_eq!(first.blocks[0].text, "before");
        assert_eq!(next.blocks[0].text, "other\n");
        assert_eq!(next.blocks[1].text, "redafter");
    }
}
