//! Loopback support for integration tests and developer tools only.
//! Neither receiver requires the desktop to load the module or its test code.
mod bridge;
mod receiver;
mod server;

pub use bridge::{Direction, Frame, SdkBridge};
pub use receiver::{Receiver, Request, Response};
