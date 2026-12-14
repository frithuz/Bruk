//! Build identity shared with the macOS packaging scripts.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Dev,
    Release,
}

struct Identity {
    name: &'static str,
    id: &'static str,
    icon: &'static str,
    updates: bool,
}

include!(concat!(env!("OUT_DIR"), "/channel.rs"));

impl Channel {
    pub const fn current() -> Self {
        CURRENT
    }

    /// Read directly from the signed image by the packager and updater.
    pub fn embedded_marker() -> &'static [u8] {
        &MARKER
    }

    const fn identity(self) -> &'static Identity {
        match self {
            Self::Dev => &DEV,
            Self::Release => &RELEASE,
        }
    }

    pub const fn name(self) -> &'static str {
        self.identity().name
    }

    pub const fn identifier(self) -> &'static str {
        self.identity().id
    }

    pub const fn icon(self) -> &'static str {
        self.identity().icon
    }

    pub const fn updates_enabled(self) -> bool {
        self.identity().updates
    }
}
