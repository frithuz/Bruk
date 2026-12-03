//! The socket of Bruk's own MCP server, spoken to directly as the relay would.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use factory_module_api::{
    CancelToken,
    agent::{BRUK_MCP_TOKEN_ENV, McpServerTransport},
};
use serde_json::{Value, json};

use super::{BrukMcpHost, BrukTool, BrukToolCall, BrukTools, McpRelay};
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
        stream.write_all(format!("{token}\n").as_bytes()).unwrap();
        let lines = BufReader::new(stream.try_clone().unwrap());
        Self { stream, lines }
    }

    fn send(&mut self, message: &Value) {
        self.stream
            .write_all(format!("{message}\n").as_bytes())
            .unwrap();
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
        client.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        assert_eq!(client.next(), None, "{token:?} got an answer");
    }
    // Another session's token doesn't open this one.
    let (_, other_tools, _) = self::host();
    let other = host.open(other_tools, "other").unwrap();
    let mut client = Client::connect(endpoint.socket(), other.token());
    client.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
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

#[test]
fn a_host_without_a_relay_serves_no_tools() {
    let (_, tools, _) = host();
    let host = BrukMcpHost::new(None, "1.2.3");
    let error = host.open(tools, "test").err().unwrap();
    assert!(error.contains("relay"), "{error}");
    assert_eq!(host.dir(), None);
}
