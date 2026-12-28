//! A server that answers fixed JSON and remembers what it was asked.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::HttpProxyClient;

pub(super) struct StubServer {
    pub(super) http: HttpProxyClient,
    asked: Arc<Mutex<Vec<String>>>,
}

impl StubServer {
    /// `answers` are `(path, body)`; any other path is a 404.
    pub(super) fn start(answers: Vec<(&'static str, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut head = Vec::new();
                let mut byte = [0_u8; 1];
                while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let mut words = head.split_whitespace();
                let (method, target) = (words.next(), words.next());
                let (Some(method), Some(target)) = (method, target) else {
                    continue;
                };
                log.lock().unwrap().push(format!("{method} {target}"));
                let path = target.split('?').next().unwrap_or_default();
                let answer = answers.iter().find(|(p, _)| *p == path);
                let (status, body) = match answer {
                    Some((_, body)) => ("200 OK", body.to_string()),
                    None => ("404 Not Found", "{}".to_owned()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let connection = Connection {
            url,
            token: "synthetic".into(),
            profile: "default".into(),
            ..Connection::default()
        };
        Self {
            http: HttpProxyClient::new(connection).unwrap(),
            asked,
        }
    }

    pub(super) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}
