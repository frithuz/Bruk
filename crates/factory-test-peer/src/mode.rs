/// Select the test behavior by installed executable name. All modes run
/// from the same native image. No script or command is read from the package.
#[derive(Clone, Copy, PartialEq)]
pub enum Peer {
    Notes,
    Approval,
}

impl Peer {
    pub fn name(self) -> &'static str {
        match self {
            Self::Notes => "notes",
            Self::Approval => "start",
        }
    }
}
