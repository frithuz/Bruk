use super::*;
use std::net::{TcpListener, TcpStream};

fn request(listener: &TcpListener, verb: &str) -> (TcpStream, String, Value) {
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut headers = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(len) = lower.strip_prefix("content-length:") {
            length = len.trim().parse().unwrap();
        }
        headers.push_str(&lower);
    }
    assert!(headers.starts_with(verb), "{headers}");
    assert!(headers.contains("authorization: bearer sample-token"));
    let mut data = vec![0; length];
    reader.read_exact(&mut data).unwrap();
    let message = if length == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&data).unwrap()
    };
    (socket, headers, message)
}

fn respond(socket: &mut TcpStream, extra: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn mcp_lists_http_and_legacy_sse_tools_with_session_headers_and_no_calls() {
    for legacy in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut events = legacy.then(|| {
                let (mut socket,_,_) = request(&listener,"get /mcp ");
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: endpoint\ndata: /send?session=1\n\n").unwrap();
                socket
            });
            for method in ["initialize", "notifications/initialized", "tools/list"] {
                let (mut socket, headers, rpc) = request(
                    &listener,
                    if legacy {
                        "post /send?session=1 "
                    } else {
                        "post /mcp "
                    },
                );
                assert_eq!(rpc["method"], method);
                if !legacy && method != "initialize" {
                    assert!(headers.contains("mcp-session-id: test"));
                    assert!(headers.contains("mcp-protocol-version: 2025-06-18"));
                }
                if method == "notifications/initialized" || legacy {
                    write!(
                        socket,
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                    if method == "notifications/initialized" {
                        continue;
                    }
                }
                let result = if method == "initialize" {
                    json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}})
                } else {
                    json!({"tools":[{"name":"update_issue"},{"name":"query","annotations":{"readOnlyHint":true}}]})
                };
                let reply = json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                let data = format!(": heartbeat\n\nevent: message\ndata: {reply}\n\n");
                if let Some(stream) = &mut events {
                    stream.write_all(data.as_bytes()).unwrap();
                } else if method == "initialize" {
                    respond(
                        &mut socket,
                        "Content-Type: application/json\r\nMcp-Session-Id: test\r\n",
                        &reply.to_string(),
                    );
                } else {
                    respond(&mut socket, "Content-Type: text/event-stream\r\n", &data);
                }
            }
        });
        let headers =
            BTreeMap::from([("Authorization".to_owned(), "Bearer sample-token".to_owned())]);
        let tools = remote(&url, &headers, legacy, &CancelToken::new()).unwrap();
        server.join().unwrap();
        assert_eq!(
            tools,
            [
                ListedTool {
                    name: "query".into(),
                    read_only_hint: Some(true)
                },
                ListedTool {
                    name: "update_issue".into(),
                    read_only_hint: None
                }
            ]
        );
    }
}

#[test]
fn mcp_rejects_cross_origin_endpoints_bad_pages_and_untrusted_error_text() {
    for endpoint_url in [
        "//other.example/send",
        "https://other.example/send",
        "http://example.org/send",
    ] {
        assert!(endpoint("https://example.org/sse", endpoint_url).is_err());
    }
    for page in [
        json!({"result":{"tools":[{"name":"*"}]}}),
        json!({"result":{"tools":[{"name":"read"},{"name":"read"}]}}),
        json!({"result":{"tools":[], "nextCursor":"same"}}),
        json!({"error":{"message":"sensitive-test-value"}}),
    ] {
        let result = discover(&CancelToken::new(), |msg, _| {
            let mut response = match msg["method"].as_str().unwrap() {
                "initialize" => json!({"result":{"protocolVersion":"2025-06-18"}}),
                "notifications/initialized" => return Ok(Value::Null),
                "tools/list" => page.clone(),
                _ => panic!("unexpected method"),
            };
            response["jsonrpc"] = json!("2.0");
            response["id"] = msg["id"].clone();
            Ok(response)
        });
        assert!(!result.unwrap_err().contains("sensitive-test-value"));
    }
}
