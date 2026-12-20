//! Standalone module packaging and loopback support for integration tests and developer tools.
mod bridge;
mod package;
mod receiver;
mod server;

pub use bridge::{Direction, Frame, SdkBridge};
pub use package::{Package, package_example};
pub use receiver::{Receiver, Request, Response};
