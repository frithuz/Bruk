//! Run the protocol suite on hosts that cannot link the desktop.
fn main() {
    std::process::exit(factory_mcp::run_if_asked(|| "0.0.0".into()).unwrap_or(2));
}
