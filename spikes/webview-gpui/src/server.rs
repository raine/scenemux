//! Loopback HTTP server: the host page at `/__host.html`, everything else
//! from `root`. Requested paths are logged, as the design's dependency
//! recording would use them.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

const HOST: &str = include_str!("host.html");

pub fn start(root: PathBuf) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let root = root.clone();
            std::thread::spawn(move || {
                let _ = handle(stream, &root);
            });
        }
    });
    port
}

fn handle(stream: TcpStream, root: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        // Skip headers; keep-alive requests follow on the same stream.
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 || h == "\r\n" {
                break;
            }
        }
        let path = path.split(['?', '#']).next().unwrap_or("/");
        let path = percent_decode(path);
        let (status, ctype, body) = if path == "/__host.html" {
            ("200 OK", "text/html; charset=utf-8", HOST.as_bytes().to_vec())
        } else {
            let rel = path.trim_start_matches('/');
            let file = root.join(rel);
            if rel.split('/').any(|p| p == "..") {
                ("403 Forbidden", "text/plain", b"forbidden".to_vec())
            } else {
                match std::fs::read(&file) {
                    Ok(b) => {
                        eprintln!("[serve] {rel}");
                        ("200 OK", content_type(&file), b)
                    }
                    Err(_) => {
                        eprintln!("[serve] 404 {rel}");
                        ("404 Not Found", "text/plain", b"not found".to_vec())
                    }
                }
            }
        };
        let mut s = &stream;
        write!(
            s,
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n",
            body.len()
        )?;
        s.write_all(&body)?;
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}
