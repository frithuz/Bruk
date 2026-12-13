//! The installed manual, independent of the project and of the help server.
mod reader;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Location {
    page: &'static str,
    section: Option<&'static str>,
}

impl Default for Location {
    fn default() -> Self {
        Self {
            page: "index",
            section: None,
        }
    }
}
