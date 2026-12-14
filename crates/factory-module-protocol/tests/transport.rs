//! Exercise the public transport across pipes and against an independently driven peer.
use std::{
    io,
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use factory_module_api::CancelToken;
use factory_module_protocol::{Peer, RpcError};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);
type Reply = Result<Value, RpcError>;

fn prompt(peer: &Peer, cancel: &CancelToken) -> Receiver<Reply> {
    let (send, recv) = mpsc::channel();
    let peer = peer.clone();
    let cancel = cancel.clone();
    thread::spawn(move || {
        let result = peer.call("session.prompt", json!({"session":1}), &cancel, WAIT);
        let _ = send.send(result);
    });
    recv
}

#[test]
fn a_permission_question_allows_steering_another_session_and_cancellation() {
    let (host_in, module_out) = io::pipe().unwrap();
    let (module_in, host_out) = io::pipe().unwrap();
    let (asking, question) = mpsc::channel();
    let (send, events) = mpsc::channel();
    let host = Peer::start(
        host_in,
        host_out,
        move |_, method, params, cancel| match method {
            "session.request_permission" => {
                asking.send(cancel.clone()).unwrap();
                cancel.wait_timeout(WAIT);
                Err(RpcError::cancelled())
            }
            "session.on_event" => {
                send.send(params).unwrap();
                Ok(Value::Null)
            }
            _ => Err(RpcError::unknown()),
        },
    );
    let module = Peer::start(module_in, module_out, |peer, method, params, cancel| {
        match method {
            "session.prompt" if params["session"] == 1 => {
                peer.call("session.request_permission", params, cancel, WAIT)
            }
            "session.prompt" => {
                // Each chunk needs its own acknowledgement before this turn can finish.
                for text in ["first\n", "second", "last"] {
                    let event = json!({"event":"message_chunk","text":text});
                    let args = json!({"session":params["session"],"event":event});
                    peer.call("session.on_event", args, cancel, WAIT)?;
                }
                Ok(json!("done"))
            }
            "session.steer" => Ok(Value::Null),
            _ => Err(RpcError::unknown()),
        }
    });

    let stop = CancelToken::new();
    let waiting = prompt(&host, &stop);
    let permission = question.recv_timeout(WAIT).unwrap();
    let run = CancelToken::new();
    assert_eq!(
        host.call("session.steer", json!({"session":1}), &run, WAIT)
            .unwrap(),
        Value::Null
    );
    assert_eq!(
        host.call("session.prompt", json!({"session":2}), &run, WAIT)
            .unwrap(),
        "done"
    );
    for text in ["first\n", "second", "last"] {
        let params = events.recv_timeout(WAIT).unwrap();
        assert_eq!(params["session"], 2);
        assert_eq!(params["event"]["text"], text);
    }
    assert!(matches!(waiting.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(!permission.is_cancelled());
    stop.cancel();
    assert_eq!(
        waiting.recv_timeout(WAIT).unwrap(),
        Err(RpcError::cancelled())
    );
    // The original call was cancelled locally. Its nested callback must stop too.
    assert!(permission.wait_timeout(WAIT));
    assert!(!host.is_closed());
    host.close();
    assert!(module.disconnected().wait_timeout(WAIT));
}

#[cfg(unix)]
mod wire {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixStream,
    };

    use factory_module_protocol::{MAX_FRAME, MAX_ID, MAX_PENDING};

    use super::*;

    fn connect(
        handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Reply + Send + Sync + 'static,
    ) -> (Peer, BufReader<UnixStream>) {
        let (socket, remote) = UnixStream::pair().unwrap();
        remote.set_read_timeout(Some(WAIT)).unwrap();
        remote.set_write_timeout(Some(WAIT)).unwrap();
        let peer = Peer::start(socket.try_clone().unwrap(), socket, handler);
        (peer, BufReader::new(remote))
    }

    fn read(remote: &mut BufReader<UnixStream>) -> Value {
        let mut line = String::new();
        remote.read_line(&mut line).unwrap();
        assert!(line.ends_with('\n'), "missing complete frame");
        serde_json::from_str(&line).unwrap()
    }

    fn send(remote: &mut BufReader<UnixStream>, frame: Value) {
        writeln!(remote.get_mut(), "{frame}").unwrap();
    }

    #[test]
    fn out_of_order_duplicate_and_unknown_replies_cannot_cross_calls() {
        let (peer, mut wire) = connect(|_, _, _, _| Err(RpcError::unknown()));
        let first = prompt(&peer, &CancelToken::new());
        let a = read(&mut wire)["id"].as_u64().unwrap();
        let second = prompt(&peer, &CancelToken::new());
        let b = read(&mut wire)["id"].as_u64().unwrap();
        assert!(0 < a && a < b && b < MAX_ID);

        for (id, result) in [(MAX_ID, "unknown"), (b, "second"), (b, "duplicate")] {
            send(&mut wire, json!({"jsonrpc":"2.0","id":id,"result":result}));
        }
        assert_eq!(second.recv_timeout(WAIT).unwrap().unwrap(), "second");
        let error = json!({"code":-32602,"message":"Bad session","data":{"session":1}});
        send(&mut wire, json!({"jsonrpc":"2.0","id":a,"error":error}));
        let error = first.recv_timeout(WAIT).unwrap().unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(error.message, "Bad session");
        assert_eq!(error.data, Some(json!({"session":1})));
    }

    #[test]
    fn timeout_sends_cancellation_and_the_late_reply_is_ignored() {
        let (peer, mut wire) = connect(|_, _, _, _| Err(RpcError::unknown()));
        let err = peer
            .call(
                "slow",
                json!({}),
                &CancelToken::new(),
                Duration::from_millis(50),
            )
            .unwrap_err();
        assert_eq!(err, RpcError::timeout());
        let id = read(&mut wire)["id"].as_u64().unwrap();
        assert_eq!(
            read(&mut wire),
            json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}})
        );

        let next = prompt(&peer, &CancelToken::new());
        let current = read(&mut wire)["id"].as_u64().unwrap();
        assert!(current > id);
        send(&mut wire, json!({"jsonrpc":"2.0","id":id,"result":"late"}));
        send(
            &mut wire,
            json!({"jsonrpc":"2.0","id":current,"result":"current"}),
        );
        assert_eq!(next.recv_timeout(WAIT).unwrap().unwrap(), "current");
    }

    #[test]
    fn only_a_missed_deadline_after_dispatch_retires_a_supervised_peer() {
        let (peer, mut wire) = connect(|_, _, _, _| Err(RpcError::unknown()));
        peer.monitor_timeouts();
        let cancel = CancelToken::new();
        assert_eq!(
            peer.call("slow", json!({}), &cancel, Duration::ZERO),
            Err(RpcError::timeout())
        );
        assert!(!peer.is_closed());

        // A remote application reporting a timeout is itself a valid reply.
        let first = prompt(&peer, &cancel);
        let id = read(&mut wire)["id"].clone();
        send(
            &mut wire,
            json!({"jsonrpc":"2.0","id":id,"error":RpcError::timeout()}),
        );
        assert_eq!(first.recv_timeout(WAIT).unwrap(), Err(RpcError::timeout()));
        assert!(!peer.timed_out());

        let second = prompt(&peer, &cancel);
        let id = read(&mut wire)["id"].clone();
        cancel.cancel();
        assert_eq!(
            second.recv_timeout(WAIT).unwrap(),
            Err(RpcError::cancelled())
        );
        assert_eq!(read(&mut wire)["params"]["id"], id);
        send(
            &mut wire,
            json!({"jsonrpc":"2.0","id":id,"error":RpcError::cancelled()}),
        );

        let pending = prompt(&peer, &CancelToken::new());
        assert_eq!(read(&mut wire)["method"], "session.prompt");
        assert_eq!(
            peer.call(
                "slow",
                json!({}),
                &CancelToken::new(),
                Duration::from_millis(100)
            ),
            Err(RpcError::timeout())
        );
        assert_eq!(
            pending.recv_timeout(WAIT).unwrap(),
            Err(RpcError::disconnected())
        );
        assert!(peer.is_closed() && peer.timed_out());
        assert_eq!(read(&mut wire)["method"], "slow");
        assert_eq!(
            peer.call("slow", json!({}), &CancelToken::new(), WAIT),
            Err(RpcError::disconnected())
        );
    }

    #[test]
    fn a_completed_request_id_cannot_be_used_for_another_operation() {
        let (send_id, received) = mpsc::channel();
        let (peer, mut wire) = connect(move |_, _, params, _| {
            send_id.send(params).unwrap();
            Ok(Value::Null)
        });
        let frame = json!({"jsonrpc":"2.0","id":1,"method":"change","params":{}});
        send(&mut wire, frame.clone());
        assert_eq!(
            read(&mut wire),
            json!({"jsonrpc":"2.0","id":1,"result":null})
        );
        send(&mut wire, frame);
        assert!(peer.disconnected().wait_timeout(WAIT));
        assert_eq!(received.try_iter().count(), 1);
    }

    #[test]
    fn partial_eof_never_delivers_even_a_valid_json_result() {
        let (peer, mut wire) = connect(|_, _, _, _| Err(RpcError::unknown()));
        let call = prompt(&peer, &CancelToken::new());
        let id = read(&mut wire)["id"].clone();
        let reply = json!({"jsonrpc":"2.0","id":id,"result":"unfinished"});
        write!(wire.get_mut(), "{reply}").unwrap();
        drop(wire);
        assert!(peer.disconnected().wait_timeout(WAIT));
        assert_eq!(call.recv_timeout(WAIT).unwrap(), Err(RpcError::protocol()));
    }

    #[test]
    fn full_outgoing_limit_rejects_new_work_and_eof_fails_every_waiter() {
        let (peer, mut wire) = connect(|_, _, _, _| Err(RpcError::unknown()));
        let cancel = CancelToken::new();
        let mut waiting = Vec::new();
        for _ in 0..MAX_PENDING {
            waiting.push(prompt(&peer, &cancel));
            read(&mut wire);
        }
        let extra = peer.call("extra", json!({}), &cancel, WAIT).unwrap_err();
        assert_eq!(extra, RpcError::busy());
        drop(wire);
        assert!(peer.disconnected().wait_timeout(WAIT));
        for call in waiting {
            assert_eq!(
                call.recv_timeout(WAIT).unwrap(),
                Err(RpcError::disconnected())
            );
        }
    }

    #[test]
    fn incoming_limit_still_allows_cancellation_and_reverse_requests() {
        let (started, handlers) = mpsc::channel();
        let (peer, mut wire) = connect(move |_, _, _, cancel| {
            started.send(cancel.clone()).unwrap();
            cancel.wait_timeout(WAIT);
            Err(RpcError::cancelled())
        });
        for id in 1..=MAX_PENDING + 1 {
            send(
                &mut wire,
                json!({"jsonrpc":"2.0","id":id,"method":"work","params":{}}),
            );
        }
        let overflow = read(&mut wire);
        assert_eq!(overflow["id"], MAX_PENDING + 1);
        assert_eq!(overflow["error"]["code"], RpcError::busy().code);

        // A request cancelled before its worker starts need never enter the handler.
        let tokens: Vec<_> = (0..MAX_PENDING)
            .map(|_| handlers.recv_timeout(WAIT).unwrap())
            .collect();
        let reverse = prompt(&peer, &CancelToken::new());
        let id = read(&mut wire)["id"].clone();
        send(&mut wire, json!({"jsonrpc":"2.0","id":id,"result":"ok"}));
        assert_eq!(reverse.recv_timeout(WAIT).unwrap().unwrap(), "ok");

        let cancel = json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":1}});
        send(&mut wire, cancel.clone());
        let cancelled = read(&mut wire);
        assert_eq!(cancelled["id"], 1);
        assert_eq!(cancelled["error"]["code"], -32800);
        // A late cancellation is a no-op, with no reply of its own.
        send(&mut wire, cancel);
        send(
            &mut wire,
            json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":2}}),
        );
        assert_eq!(read(&mut wire)["id"], 2);
        drop(wire);
        assert!(peer.disconnected().wait_timeout(WAIT));
        assert!(tokens.iter().all(CancelToken::is_cancelled));
    }

    #[test]
    fn a_stalled_reader_cannot_create_an_unbounded_reply_queue() {
        let (peer, mut wire) = connect(|_, method, _, _| match method {
            "large" => Ok(Value::String("x".repeat(MAX_FRAME / 2))),
            _ => Ok(Value::Null),
        });
        send(
            &mut wire,
            json!({"jsonrpc":"2.0","id":1,"method":"large","params":{}}),
        );
        // Stop reading partway through a reply larger than the socket buffer.
        wire.read_exact(&mut [0]).unwrap();
        let mut requests = String::new();
        for id in 2..=MAX_PENDING + 2 {
            let frame = json!({"jsonrpc":"2.0","id":id,"method":"small","params":{}});
            requests.push_str(&frame.to_string());
            requests.push('\n');
        }
        wire.get_mut().write_all(requests.as_bytes()).unwrap();
        assert!(peer.disconnected().wait_timeout(WAIT));
    }
}
