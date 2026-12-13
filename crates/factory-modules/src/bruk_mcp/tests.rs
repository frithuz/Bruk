//! The socket of Bruk's own MCP server, spoken to directly as the relay would.

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelToken,
    agent::{BRUK_MCP_TOKEN_ENV, McpServerTransport},
};
use serde_json::{Value, json};

use super::{
    BrukMcpHost, BrukTool, BrukToolCall, BrukTools, MCP_RELAY_FLAG, McpRelay,
    server::{MAX_UNAUTHENTICATED, SUPPORTED_PROTOCOLS},
};
use crate::lock;

/// A host whose sessions' tools are `echo`, which answers with its `text`, `fail`, which
/// fails, and `wait`, which waits to be cancelled and reports it on `cancelled`.
fn host() -> (BrukMcpHost, BrukTools, mpsc::Receiver<String>) {
    let (cancelled, seen) = mpsc::channel();
    let cancelled = Mutex::new(cancelled);
    let handler = move |call: &BrukToolCall, cancel: &CancelToken| match call.tool.as_str() {
        "echo" => Ok(call.arguments["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()),
        "fail" => Err("no such subagent".to_owned()),
        "wait" => {
            cancel.wait_timeout(Duration::from_secs(30));
            let _ = lock(&cancelled).send(call.tool.clone());
            Ok("late".to_owned())
        }
        _ => panic!("an unknown tool reached the handler"),
    };
    let tools = BrukTools::new(Arc::new(handler))
        .with_tool(
            BrukTool::new("echo", "Says it back.").with_input_schema(json!({
                "type": "object", "properties": { "text": { "type": "string" } },
            })),
        )
        .with_tool(BrukTool::new("fail", "Fails."))
        .with_tool(BrukTool::new("wait", "Waits."))
        .with_instructions("Call echo.");
    (
        BrukMcpHost::new(Some(McpRelay::new("/bin/relay", ["--relay"])), "1.2.3"),
        tools,
        seen,
    )
}

/// A connection to a socket, as the relay makes it.
struct Client {
    stream: UnixStream,
    lines: BufReader<UnixStream>,
}

impl Client {
    fn connect(socket: &Path, token: &str) -> Self {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // The server closes a connection as it comes while too many wait for the token, perhaps
        // before the token is written: the connection then reads as closed.
        write_unless_closed(&mut stream, format!("{token}\n").as_bytes());
        let lines = BufReader::new(stream.try_clone().unwrap());
        Self { stream, lines }
    }

    fn send(&mut self, message: &Value) {
        self.stream
            .write_all(format!("{message}\n").as_bytes())
            .unwrap();
    }

    /// Sends `message` on a connection the server may have refused: it closes one as soon as it
    /// has read a wrong token, so the write fails if it comes after, and lands if it comes before.
    /// Either way, what tells is that no answer comes back ([`Client::next`]).
    fn send_unless_closed(&mut self, message: &Value) {
        write_unless_closed(&mut self.stream, format!("{message}\n").as_bytes());
    }

    /// The next line, or `None` when the connection closed.
    fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.lines.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        self.next().expect("an answer")
    }
}

/// Writes `bytes` to `stream`, unless the server has closed the connection already: the write
/// then fails with a broken pipe, or a reset on a platform that says so.
fn write_unless_closed(stream: &mut UnixStream, bytes: &[u8]) {
    if let Err(err) = stream.write_all(bytes) {
        assert!(
            matches!(
                err.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
            ),
            "{err}"
        );
    }
}

#[test]
fn the_server_is_the_relay_with_the_socket_in_its_arguments_and_the_token_in_its_environment() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let config = endpoint.server_config();
    assert_eq!(config.name, "bruk");
    let McpServerTransport::Stdio { command, args, env } = config.transport else {
        panic!("{config:?}");
    };
    assert_eq!(command, "/bin/relay");
    assert_eq!(
        args,
        [
            "--relay".to_owned(),
            endpoint.socket().display().to_string()
        ]
    );
    assert!(!args.iter().any(|arg| arg.contains(endpoint.token())));
    assert_eq!(env.len(), 1);
    assert_eq!(env[BRUK_MCP_TOKEN_ENV], endpoint.token());
    assert_eq!(endpoint.token().len(), 64);
    // Each session has its own socket and token.
    let (_, other_tools, _) = self::host();
    let other = host.open(other_tools, "other").unwrap();
    assert_ne!(other.socket(), endpoint.socket());
    assert_ne!(other.token(), endpoint.token());
    assert!(endpoint.socket().as_os_str().len() < 104);
}

#[test]
fn a_missing_relay_is_logged_only_if_none_connected() {
    let (host, tools, _) = host();
    let absent = host.open(tools.clone(), "absent").unwrap();
    let logged = crate::log::capture("bruk::mcp", || absent.close());
    assert!(logged.contains("absent bruk_mcp.never_connected"));
    assert!(!logged.contains(absent.token()));

    let endpoint = host.open(tools, "connected").unwrap();
    let mut client = Client::connect(endpoint.socket(), endpoint.token());
    client.request(1, "ping", json!({}));
    let logged = crate::log::capture("bruk::mcp", || endpoint.close());
    assert!(!logged.contains("never_connected"));
    assert!(logged.contains("connected bruk_mcp.closed"));
}

#[test]
fn only_the_user_can_open_the_socket_and_its_folder() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let dir = endpoint.socket().parent().unwrap();
    assert_eq!(Some(dir.to_path_buf()), host.dir());
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir), 0o700);
    assert_eq!(mode(endpoint.socket()), 0o600);
    // Both belong to whoever runs Bruk, as a file it makes itself does. (Not necessarily whoever
    // owns the temporary folder: Linux's /tmp belongs to root.)
    {
        use std::os::unix::fs::MetadataExt;
        let owner = tempfile::tempfile().unwrap().metadata().unwrap().uid();
        assert_eq!(std::fs::metadata(dir).unwrap().uid(), owner);
        assert_eq!(std::fs::metadata(endpoint.socket()).unwrap().uid(), owner);
    }
    // Shutting down removes the folder with whatever is left in it.
    host.shut_down();
    assert!(!dir.exists());
}

#[test]
fn a_connection_without_the_token_is_refused() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    for token in [
        "wrong",
        "",
        &endpoint.token()[..63],
        &format!("{}x", endpoint.token()),
    ] {
        let mut client = Client::connect(endpoint.socket(), token);
        client.send_unless_closed(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        assert_eq!(client.next(), None, "{token:?} got an answer");
    }
    // Another session's token doesn't open this one.
    let (_, other_tools, _) = self::host();
    let other = host.open(other_tools, "other").unwrap();
    let mut client = Client::connect(endpoint.socket(), other.token());
    client.send_unless_closed(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    assert_eq!(client.next(), None);
    // The right one does.
    let mut client = Client::connect(endpoint.socket(), endpoint.token());
    assert!(client.request(1, "ping", json!({}))["result"].is_object());
}

#[test]
fn the_tools_are_listed_with_what_claude_needs_and_calls_are_answered() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let mut client = Client::connect(endpoint.socket(), endpoint.token());

    let init = client.request(
        1,
        "initialize",
        json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "t" } }),
    );
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], "2025-03-26");
    assert_eq!(result["serverInfo"]["name"], "bruk");
    assert_eq!(result["serverInfo"]["version"], "1.2.3");
    assert_eq!(
        result["capabilities"]["tools"],
        json!({ "listChanged": false })
    );
    assert_eq!(result["instructions"], "Call echo.");
    client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let list = client.request(2, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["echo", "fail", "wait"]);
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["_meta"]["anthropic/alwaysLoad"], true);
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
    assert_eq!(tools[0]["description"], "Says it back.");

    let echo = client.request(
        3,
        "tools/call",
        json!({ "name": "echo", "arguments": { "text": "hello" } }),
    );
    assert_eq!(
        echo,
        json!({ "jsonrpc": "2.0", "id": 3,
            "result": { "content": [{ "type": "text", "text": "hello" }] } })
    );
    let fail = client.request(4, "tools/call", json!({ "name": "fail", "arguments": {} }));
    assert_eq!(fail["result"]["isError"], true);
    assert_eq!(fail["result"]["content"][0]["text"], "no such subagent");
    let unknown = client.request(5, "tools/call", json!({ "name": "rm", "arguments": {} }));
    assert_eq!(unknown["error"]["code"], -32602);
    let other = client.request(6, "resources/list", json!({}));
    assert_eq!(other["error"]["code"], -32601);
    // String ids are answered as they came.
    let named = client.request_with_string_id();
    assert_eq!(named["id"], "call-7");
}

impl Client {
    fn request_with_string_id(&mut self) -> Value {
        self.send(
            &json!({ "jsonrpc": "2.0", "id": "call-7", "method": "tools/call",
            "params": { "name": "echo", "arguments": { "text": "x" } } }),
        );
        self.next().unwrap()
    }
}

#[test]
fn initialize_answers_with_a_protocol_version_the_server_speaks() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let mut client = Client::connect(endpoint.socket(), endpoint.token());
    let mut answered = |asked: Value| {
        let mut params = json!({ "capabilities": {}, "clientInfo": { "name": "t" } });
        if !asked.is_null() {
            params["protocolVersion"] = asked;
        }
        client.request(1, "initialize", params)["result"]["protocolVersion"].clone()
    };
    for version in SUPPORTED_PROTOCOLS {
        assert_eq!(answered(json!(version)), *version);
    }
    // One it doesn't know, newer or older, gets its newest, for the client to take or leave.
    for unknown in [
        json!("2099-01-01"),
        json!("2024-10-07"),
        json!(7),
        Value::Null,
    ] {
        assert_eq!(answered(unknown.clone()), "2025-06-18", "{unknown}");
    }
}

impl Client {
    /// Sends a ping, and says whether it was answered: not when the server closed the connection,
    /// perhaps before the ping could be sent.
    fn pings(&mut self) -> bool {
        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        self.stream
            .write_all(format!("{ping}\n").as_bytes())
            .is_ok()
            && self.next().is_some()
    }
}

/// Whether `client`'s connection was closed without an answer, as a refused one is.
fn refused(client: &mut Client) -> bool {
    !client.pings()
}

/// A connection with the endpoint's token that answers a ping, once the server has let go of the
/// connections before it.
fn connect_once_free(endpoint: &super::BrukMcpEndpoint) -> Client {
    assert!(
        endpoint.wait_until_disconnected(Duration::from_secs(10)),
        "the server never let go of the last connection"
    );
    let mut client = Client::connect(endpoint.socket(), endpoint.token());
    assert!(client.pings(), "the socket didn't let the connection in");
    client
}

#[test]
fn only_one_connection_with_the_token_is_served_at_a_time() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let mut relay = Client::connect(endpoint.socket(), endpoint.token());
    assert_eq!(relay.request(1, "ping", json!({}))["id"], 1);

    // Another process that read the token gets nowhere while the relay's connection is open...
    let mut other = Client::connect(endpoint.socket(), endpoint.token());
    assert!(refused(&mut other));
    // ...and the relay's connection carries on.
    assert_eq!(relay.request(2, "ping", json!({}))["id"], 2);

    // Once it has closed, the relay can connect again.
    drop(relay);
    let mut again = connect_once_free(&endpoint);
    assert_eq!(again.request(2, "ping", json!({}))["id"], 2);
    assert!(refused(&mut Client::connect(
        endpoint.socket(),
        endpoint.token()
    )));
}

#[test]
fn connections_waiting_for_the_token_are_capped() {
    let (host, tools, _) = host();
    let endpoint = host.open(tools, "test").unwrap();
    // Connections that never send the token, each kept waiting.
    let waiting: Vec<UnixStream> = (0..MAX_UNAUTHENTICATED)
        .map(|_| UnixStream::connect(endpoint.socket()).unwrap())
        .collect();
    // One more is closed as it comes, not left waiting for the token.
    let mut extra = UnixStream::connect(endpoint.socket()).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let started = Instant::now();
    match extra.read(&mut [0_u8; 8]) {
        Ok(read) => assert_eq!(read, 0),
        Err(err) => assert!(
            !matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "{err}"
        ),
    }
    assert!(started.elapsed() < Duration::from_secs(5));

    // Once they've gone, the relay gets in.
    drop(waiting);
    let mut relay = connect_once_free(&endpoint);
    assert_eq!(relay.request(2, "ping", json!({}))["id"], 2);
}

#[test]
fn a_cancelled_call_cancels_its_handler_and_isnt_answered() {
    let (host, tools, cancelled) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let mut client = Client::connect(endpoint.socket(), endpoint.token());
    client.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "wait", "arguments": {} } }));
    client.send(
        &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": { "requestId": 1 } }),
    );
    assert_eq!(
        cancelled.recv_timeout(Duration::from_secs(10)).unwrap(),
        "wait"
    );
    // The next answer is the ping's, not the cancelled call's.
    assert_eq!(client.request(2, "ping", json!({}))["id"], 2);
}

#[test]
fn closing_removes_the_socket_ends_connections_and_cancels_calls() {
    let (host, tools, cancelled) = host();
    let endpoint = host.open(tools, "test").unwrap();
    let socket = endpoint.socket().to_path_buf();
    let mut client = Client::connect(&socket, endpoint.token());
    client.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "wait", "arguments": {} } }));
    // The call has started before the socket closes.
    assert_eq!(client.request(2, "ping", json!({}))["id"], 2);
    drop(endpoint);
    assert!(!socket.exists());
    assert_eq!(client.next(), None, "the connection stays open");
    assert_eq!(
        cancelled.recv_timeout(Duration::from_secs(10)).unwrap(),
        "wait"
    );
    assert!(UnixStream::connect(&socket).is_err());
}

/// The only test in this binary that looks for the relay's flag, so that nothing has before it.
#[test]
fn the_running_binary_is_the_relay_only_once_it_has_looked_for_the_flag() {
    // Started with the flag, a binary that never looks for it would start whatever it starts.
    let error = McpRelay::current_exe().unwrap_err();
    assert!(error.to_string().contains(MCP_RELAY_FLAG), "{error}");
    // Looking for it first thing, as the app's entry points do, and not finding it: this test
    // binary wasn't started as the relay.
    assert_eq!(McpRelay::run_if_asked(), None);
    assert_eq!(
        McpRelay::current_exe().unwrap(),
        McpRelay::new(std::env::current_exe().unwrap(), [MCP_RELAY_FLAG])
    );
}

#[test]
fn a_host_without_a_relay_serves_no_tools() {
    let (_, tools, _) = host();
    let host = BrukMcpHost::new(None, "1.2.3");
    let error = host.open(tools, "test").err().unwrap();
    assert!(error.contains("relay"), "{error}");
    assert_eq!(host.dir(), None);
}
