//! The release server Bruk's updates come from in these tests.
use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

pub const MANIFEST: &str = "/latest.json";
pub const SIGNATURE: &str = "/latest.json.sig";
pub const ARCHIVE: &str = "/Bruk.tar.gz";

/// The path of each request so far, in order.
pub struct Requests(Arc<Mutex<Vec<String>>>);

impl Requests {
    pub fn seen(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Answers requests on `listener` until the test's process exits: with what `body` gives for their
/// path, or a 404.
pub fn serve(
    listener: TcpListener,
    body: impl Fn(&str) -> Option<Vec<u8>> + Send + 'static,
) -> Requests {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            // A client may go away in the middle of a request.
            let _ = answer(stream, &seen, &body);
        }
    });
    Requests(requests)
}

fn answer(
    mut stream: TcpStream,
    seen: &Mutex<Vec<String>>,
    body: impl Fn(&str) -> Option<Vec<u8>>,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    let Some(path) = request.split_whitespace().nth(1) else {
        return Ok(());
    };
    for header in lines {
        if header?.is_empty() {
            break;
        }
    }
    seen.lock().unwrap().push(path.to_owned());
    let (status, body) = match body(path) {
        Some(body) => ("200 OK", body),
        None => ("404 Not Found", Vec::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}
