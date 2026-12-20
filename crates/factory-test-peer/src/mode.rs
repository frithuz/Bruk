/// Select the test behavior by installed executable name. All modes run
/// from the same native image. No script or command is read from the package.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Peer {
    Notes,
    Approval,
    Handshake,
    EarlySettings,
    ErrorHello,
    MalformedHello,
    SilentHello,
    SilentShutdown,
    HungCall,
    CancelCall,
    Lifecycle,
    Export,
    McpDiscovery,
    McpTracker,
}

impl Peer {
    pub fn name(self) -> &'static str {
        match self {
            Self::Notes => "notes",
            Self::Approval => "start",
            Self::Handshake => "handshake",
            Self::EarlySettings => "early-settings",
            Self::ErrorHello => "error-hello",
            Self::MalformedHello => "malformed-hello",
            Self::SilentHello => "silent-hello",
            Self::SilentShutdown => "silent-shutdown",
            Self::HungCall => "hung-call",
            Self::CancelCall => "cancel-call",
            Self::Lifecycle => "lifecycle",
            Self::Export => "export",
            Self::McpDiscovery => "mcp-discovery",
            Self::McpTracker => "mcp-tracker",
        }
    }
}
