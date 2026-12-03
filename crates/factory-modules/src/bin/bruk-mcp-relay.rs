//! The relay to Bruk's own MCP server, as an executable of its own: `bruk-mcp-relay <socket>`, with
//! the session's token in `BRUK_MCP_TOKEN`. Tests give it to agents; the app gives them its own
//! binary in helper mode, which runs the same relay.

fn main() {
    std::process::exit(factory_modules::relay_main(std::env::args_os().skip(1)));
}
