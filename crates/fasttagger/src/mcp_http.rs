//! MCP over HTTP ([`crate::mcp`] has the messages): requests with one answer each, on the loopback
//! address, with threads and nothing else. Only a `ui-test` build has it, for [`crate::window_mcp`].
//!
//! The server has no login. What keeps others out: it listens on 127.0.0.1 only, and it answers no
//! browser (a page of another site that posts to the port names itself in `Origin`, or comes with
//! another `Host`).

use crate::mcp::{self, Server};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

/// Whoever connects and sends nothing is not waited for longer.
const CONNECTION: Duration = Duration::from_secs(30);
/// The longest head and body of a request.
const HEAD: u64 = 16 * 1024;
const BODY: usize = 1024 * 1024;

/// Calls a tool by its name.
pub type Call = Box<dyn Fn(&str, Value) -> mcp::Answer + Send + Sync>;

/// A port that was taken.
pub type Port = TcpListener;

/// Takes the port. Only programs of this computer reach it.
pub fn bind(port: u16) -> std::io::Result<Port> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
}

/// Answers at the port from now on, on threads of its own.
pub fn serve(listener: Port, server: Server, call: Call) -> std::io::Result<()> {
    let address = listener.local_addr()?;
    let server = Arc::new((server, call));
    std::thread::Builder::new().name("mcp".to_string()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                // Too many open files, for example: that may be over soon.
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let server = Arc::clone(&server);
            let thread = std::thread::Builder::new().name("mcp-call".to_string());
            // Whoever gets no thread gets no answer.
            let _ = thread.spawn(move || connection(&stream, address, &server.0, &server.1));
        }
    })?;
    Ok(())
}

/// Reads one request and answers it. A connection that breaks off is not the server's failure.
fn connection(stream: &TcpStream, address: SocketAddr, server: &Server, call: &Call) {
    let _ = stream.set_read_timeout(Some(CONNECTION));
    let _ = stream.set_write_timeout(Some(CONNECTION));
    let (status, body) = match read(stream, address) {
        Ok(body) => {
            let answer = match serde_json::from_str(&body) {
                Ok(message) => mcp::answer(server, &message, &mut |tool, arguments| call(tool, arguments)),
                Err(_) => Some(mcp::not_json()),
            };
            match answer {
                Some(answer) => ("200 OK", answer.to_string()),
                None => ("202 Accepted", String::new()),
            }
        }
        Err(status) => (status, String::new()),
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

/// The body of a request that may be answered, or the status that refuses it.
fn read(stream: &TcpStream, address: SocketAddr) -> Result<String, &'static str> {
    const BAD: &str = "400 Bad Request";
    let mut reader = BufReader::new(stream);
    let mut head = reader.by_ref().take(HEAD);
    let mut line = || -> Result<String, &'static str> {
        let mut line = String::new();
        let read = head.read_line(&mut line).map_err(|_| BAD)?;
        // The end of the connection or of what is allowed, in the middle of a line.
        if read == 0 || !line.ends_with('\n') {
            return Err(BAD);
        }
        Ok(line.trim_end().to_string())
    };
    let request = line()?;
    let mut length = None;
    let mut host = String::new();
    loop {
        let header = line()?;
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').ok_or(BAD)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = Some(value.parse::<usize>().map_err(|_| BAD)?),
            "host" => host = value.to_string(),
            "origin" => return Err("403 Forbidden"),
            _ => {}
        }
    }
    let port = address.port();
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Err("403 Forbidden");
    }
    let mut words = request.split(' ');
    if words.next() != Some("POST") {
        return Err("405 Method Not Allowed");
    }
    if words.next() != Some("/mcp") {
        return Err("404 Not Found");
    }
    let length = length.ok_or("411 Length Required")?;
    if length > BODY {
        return Err("413 Content Too Large");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|_| BAD)?;
    String::from_utf8(body).map_err(|_| BAD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_program_of_this_computer_is_answered() {
        let listener = bind(0).unwrap();
        let address = listener.local_addr().unwrap();
        assert!(address.ip().is_loopback());
        let tools = mcp::tests::server().tools;
        let call: Call = Box::new(move |tool, arguments| mcp::tests::call(&tools, tool, &arguments));
        serve(listener, mcp::tests::server(), call).unwrap();
        let answer = |request: &str| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.set_read_timeout(Some(CONNECTION)).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut said = String::new();
            stream.read_to_string(&mut said).unwrap();
            said
        };
        let send = |request: &str| answer(request).lines().next().unwrap_or_default().to_string();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let length = format!("Content-Length: {}\r\n", body.len());
        let port = address.port();
        let host = format!("Host: 127.0.0.1:{port}\r\n");
        let ok = "HTTP/1.1 200 OK";
        assert_eq!(send(&format!("POST /mcp HTTP/1.1\r\n{host}{length}\r\n{body}")), ok);
        assert_eq!(
            send(&format!(
                "POST /mcp HTTP/1.1\r\nhost: localhost:{port}\r\n{length}\r\n{body}"
            )),
            ok
        );
        let no_json = answer(&format!("POST /mcp HTTP/1.1\r\n{host}Content-Length: 1\r\n\r\n{{"));
        assert!(no_json.contains("-32700"), "{no_json}");
        for (head, status) in [
            // A page in a browser, with its own name or with one that leads here.
            (
                format!("POST /mcp HTTP/1.1\r\n{host}Origin: http://example.org\r\n{length}"),
                403,
            ),
            (format!("POST /mcp HTTP/1.1\r\n{host}Origin: null\r\n{length}"), 403),
            (
                format!("POST /mcp HTTP/1.1\r\nHost: example.org:{port}\r\n{length}"),
                403,
            ),
            (format!("POST /mcp HTTP/1.1\r\n{length}"), 403),
            (format!("GET /mcp HTTP/1.1\r\n{host}"), 405),
            (format!("POST / HTTP/1.1\r\n{host}{length}"), 404),
            (format!("POST /mcp HTTP/1.1\r\n{host}"), 411),
            (format!("POST /mcp HTTP/1.1\r\n{host}Content-Length: 99999999\r\n"), 413),
            (format!("POST /mcp HTTP/1.1\r\n{host}no header\r\n"), 400),
        ] {
            let said = send(&format!("{head}\r\n"));
            assert!(said.starts_with(&format!("HTTP/1.1 {status} ")), "{head}: {said}");
        }
    }
}
