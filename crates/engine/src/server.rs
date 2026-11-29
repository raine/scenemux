//! The scene server: a loopback HTTP server for one directory.
//!
//! Scene files are served at `/<path>` and, for a page load, at
//! `/__scenemux/load/<id>/<path>`. A load's relative URLs stay under its
//! prefix, so the server knows which files each load requested. Root-absolute
//! URLs (`/mock/style.css`) leave the prefix; those are attributed to a load
//! through the `Referer` header, following the chain from stylesheet to font.
//! The recorded set is what a live-reload watcher watches.
//!
//! Everything under `/__scenemux/` is reserved: it never resolves to a file.
//! Control endpoints live under `/__scenemux/control/`.
//!
//! Paths resolve lexically against the root, like `scenemux serve`: `..`
//! can't leave the root, but symlinks inside it are followed wherever they
//! point.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::scene::normalize;

/// Content types by lowercase extension, as `scenemux serve` sends them.
pub fn mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "md" => "text/markdown; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Directories whose files never affect a scene.
const SKIP: [&str; 5] = ["node_modules", "out", "target", "dist", "build"];

/// Whether a change to `rel` (relative to the root) can affect a scene:
/// false inside skipped or hidden directories, or for hidden files. Requests
/// for such files are served but not recorded.
pub fn watched(rel: &Path) -> bool {
    rel.components().all(|c| {
        let s = c.as_os_str().to_string_lossy();
        !SKIP.contains(&s.as_ref()) && !s.starts_with('.')
    })
}

const RESERVED: &str = "/__scenemux/";
const LOAD_PREFIX: &str = "/__scenemux/load/";
const CONTROL_PREFIX: &str = "/__scenemux/control/";

/// One page load, as registered with [`SceneServer::begin_load`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LoadId(pub u64);

/// The files a load requested.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadFiles {
    /// Real paths of the files served.
    pub files: BTreeSet<PathBuf>,
    /// Paths requested that weren't files (inside the root).
    pub missing: BTreeSet<PathBuf>,
}

/// A request to a control endpoint: the part of the path after
/// `/__scenemux/control/`, and the query string.
#[derive(Debug)]
pub struct ControlRequest {
    pub method: String,
    pub name: String,
    pub query: String,
}

/// A control endpoint's reply.
#[derive(Debug)]
pub struct ControlResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// Answers control requests; `None` is a 404.
pub type ControlHandler = Arc<dyn Fn(&ControlRequest) -> Option<ControlResponse> + Send + Sync>;

#[derive(Default)]
struct Loads {
    next: u64,
    files: HashMap<u64, LoadFiles>,
    /// Unprefixed URL paths attributed to a load, so their own subresources
    /// (whose Referer is that path) are attributed too.
    by_path: HashMap<String, u64>,
}

struct Shared {
    root: PathBuf,
    loads: Mutex<Loads>,
    control: Option<ControlHandler>,
}

/// A running scene server. Dropping it stops the server.
pub struct SceneServer {
    shared: Arc<Shared>,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SceneServer {
    /// Serves `root` (a real path) on 127.0.0.1 at a free port.
    pub fn start(root: &Path) -> Result<Self> {
        Self::start_with(root, None)
    }

    /// Like [`start`](Self::start), with a handler for control endpoints.
    pub fn start_with(root: &Path, control: Option<ControlHandler>) -> Result<Self> {
        if !root.is_dir() {
            bail!("{} is not a directory", root.display());
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            root: root.to_path_buf(),
            loads: Mutex::default(),
            control,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = shared.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("scene-server".into())
                .spawn(move || {
                    for stream in listener.incoming() {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(stream) = stream else { continue };
                        let shared = shared.clone();
                        let _ = std::thread::Builder::new()
                            .name("scene-request".into())
                            .spawn(move || {
                                let _ = handle(&shared, stream);
                            });
                    }
                })?
        };
        Ok(Self {
            shared,
            addr,
            stop,
            thread: Some(thread),
        })
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `http://127.0.0.1:<port>`
    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Registers a page load; its files are recorded until [`end_load`].
    ///
    /// [`end_load`]: Self::end_load
    pub fn begin_load(&self) -> LoadId {
        let mut loads = self.shared.loads.lock().unwrap();
        loads.next += 1;
        let id = loads.next;
        loads.files.insert(id, LoadFiles::default());
        LoadId(id)
    }

    /// The URL of `file` (a path inside the root) for a load.
    pub fn url(&self, load: LoadId, file: &Path) -> Result<String> {
        let rel = file.strip_prefix(&self.shared.root).map_err(|_| {
            anyhow::anyhow!(
                "{} is outside the served root {}",
                file.display(),
                self.shared.root.display()
            )
        })?;
        Ok(format!(
            "{}{LOAD_PREFIX}{}/{}",
            self.origin(),
            load.0,
            url_path(rel)
        ))
    }

    /// The files requested so far by a load.
    pub fn files(&self, load: LoadId) -> Option<LoadFiles> {
        self.shared
            .loads
            .lock()
            .unwrap()
            .files
            .get(&load.0)
            .cloned()
    }

    /// Stops recording a load and returns what it requested.
    pub fn end_load(&self, load: LoadId) -> Option<LoadFiles> {
        let mut loads = self.shared.loads.lock().unwrap();
        loads.by_path.retain(|_, id| *id != load.0);
        loads.files.remove(&load.0)
    }
}

impl Drop for SceneServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A relative path as a URL path, each segment percent-encoded.
pub fn url_path(rel: &Path) -> String {
    rel.components()
        .map(|c| encode_segment(&c.as_os_str().to_string_lossy()))
        .collect::<Vec<_>>()
        .join("/")
}

fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Strict percent-decoding to UTF-8; `None` for malformed input.
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The file a decoded URL path names under `root`, or `None` when the path
/// leaves the root.
pub fn resolve(root: &Path, decoded: &str) -> Option<PathBuf> {
    if decoded.contains('\0') {
        return None;
    }
    let mut full = root.to_path_buf();
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if full == root {
                    return None;
                }
                full.pop();
            }
            s => full.push(s),
        }
    }
    let full = normalize(&full);
    full.starts_with(root).then_some(full)
}

struct Request {
    method: String,
    target: String,
    referer: Option<String>,
    range: Option<String>,
}

fn read_request(stream: &TcpStream) -> io::Result<Option<Request>> {
    let mut r = BufReader::new(stream.take(64 * 1024));
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let mut req = Request {
        method: method.to_string(),
        target: target.to_string(),
        referer: None,
        range: None,
    };
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let v = v.trim().to_string();
            match k.trim().to_ascii_lowercase().as_str() {
                "referer" => req.referer = Some(v),
                "range" => req.range = Some(v),
                _ => {}
            }
        }
    }
    Ok(Some(req))
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

fn plain(stream: &mut TcpStream, status: u16, reason: &str, body: &str) -> io::Result<()> {
    respond(
        stream,
        status,
        reason,
        &[("Content-Type", "text/plain; charset=utf-8".into())],
        body.as_bytes(),
    )
}

/// The load a URL path belongs to: its own prefix, or the path it was
/// attributed to earlier.
fn load_of_path(loads: &Loads, path: &str) -> Option<u64> {
    if let Some(rest) = path.strip_prefix(LOAD_PREFIX) {
        return rest.split('/').next()?.parse().ok();
    }
    loads.by_path.get(path).copied()
}

/// The path part of a Referer URL.
fn referer_path(referer: &str) -> Option<&str> {
    let after_scheme = referer.split_once("://")?.1;
    let path = &after_scheme[after_scheme.find('/')?..];
    Some(path.split(['?', '#']).next().unwrap_or(path))
}

fn handle(shared: &Shared, mut stream: TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let Some(req) = read_request(&stream)? else {
        return Ok(());
    };
    let head_only = req.method == "HEAD";
    if req.method != "GET" && !head_only && !req.target.starts_with(CONTROL_PREFIX) {
        return plain(&mut stream, 405, "Method Not Allowed", "method not allowed");
    }
    let (path, query) = match req.target.split_once('?') {
        Some((p, q)) => (p, q.split('#').next().unwrap_or("")),
        None => (req.target.split('#').next().unwrap_or(""), ""),
    };

    if let Some(name) = path.strip_prefix(CONTROL_PREFIX) {
        let creq = ControlRequest {
            method: req.method.clone(),
            name: name.to_string(),
            query: query.to_string(),
        };
        let reply = match name {
            "health" => Some(ControlResponse {
                status: 200,
                content_type: "text/plain",
                body: b"ok".to_vec(),
            }),
            _ => shared.control.as_ref().and_then(|c| c(&creq)),
        };
        return match reply {
            Some(r) => respond(
                &mut stream,
                r.status,
                "OK",
                &[("Content-Type", r.content_type.into())],
                &r.body,
            ),
            None => plain(&mut stream, 404, "Not Found", "not found"),
        };
    }
    if path == "/favicon.ico" {
        return respond(&mut stream, 204, "No Content", &[], b"");
    }

    // Which load this request belongs to, and the scene path it names.
    let (load, scene_path) = {
        let mut loads = shared.loads.lock().unwrap();
        if let Some(rest) = path.strip_prefix(LOAD_PREFIX) {
            let (id, p) = rest.split_once('/').unwrap_or((rest, ""));
            (
                id.parse::<u64>()
                    .ok()
                    .filter(|id| loads.files.contains_key(id)),
                format!("/{p}"),
            )
        } else if path.starts_with(RESERVED) {
            drop(loads);
            return plain(&mut stream, 404, "Not Found", "not found");
        } else {
            let load = req
                .referer
                .as_deref()
                .and_then(referer_path)
                .and_then(|r| load_of_path(&loads, r))
                .filter(|id| loads.files.contains_key(id));
            if let Some(id) = load {
                loads.by_path.insert(path.to_string(), id);
            }
            (load, path.to_string())
        }
    };

    let Some(decoded) = percent_decode(&scene_path) else {
        return plain(&mut stream, 400, "Bad Request", "bad request");
    };
    let Some(file) = resolve(&shared.root, &decoded) else {
        return plain(&mut stream, 403, "Forbidden", "forbidden");
    };
    let rel = file
        .strip_prefix(&shared.root)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let is_file = std::fs::metadata(&file)
        .map(|m| m.is_file())
        .unwrap_or(false);
    if let Some(id) = load
        && watched(&rel)
    {
        let mut loads = shared.loads.lock().unwrap();
        if let Some(rec) = loads.files.get_mut(&id) {
            if is_file {
                rec.files
                    .insert(std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone()));
            } else {
                rec.missing.insert(file.clone());
            }
        }
    }
    if !is_file {
        return plain(&mut stream, 404, "Not Found", "not found");
    }
    serve_file(&mut stream, &file, req.range.as_deref(), head_only)
}

/// A single `bytes=` range as an inclusive `(start, end)` within `len`.
/// `Err` for an unsatisfiable range; `Ok(None)` to send the whole file.
#[allow(clippy::result_unit_err)]
pub fn parse_range(header: &str, len: u64) -> std::result::Result<Option<(u64, u64)>, ()> {
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let (a, b) = spec.split_once('-').ok_or(())?;
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        let n: u64 = b.parse().map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        (len.saturating_sub(n), len.checked_sub(1).ok_or(())?)
    } else {
        let start: u64 = a.parse().map_err(|_| ())?;
        let end = if b.is_empty() {
            len.saturating_sub(1)
        } else {
            b.parse::<u64>().map_err(|_| ())?.min(len.saturating_sub(1))
        };
        (start, end)
    };
    if range.0 >= len || range.0 > range.1 {
        return Err(());
    }
    Ok(Some(range))
}

fn serve_file(
    stream: &mut TcpStream,
    file: &Path,
    range: Option<&str>,
    head_only: bool,
) -> io::Result<()> {
    let mut f = match File::open(file) {
        Ok(f) => f,
        Err(_) => return plain(stream, 404, "Not Found", "not found"),
    };
    let len = f.metadata()?.len();
    // no-cache, not no-store: no-store keeps a browser from reusing decoded
    // images within a page.
    let mut headers = vec![
        ("Content-Type", mime(file).to_string()),
        ("Cache-Control", "no-cache".to_string()),
        ("Accept-Ranges", "bytes".to_string()),
    ];
    let (status, reason, start, count) = match range.map(|r| parse_range(r, len)) {
        Some(Err(())) => {
            headers.push(("Content-Range", format!("bytes */{len}")));
            return respond(stream, 416, "Range Not Satisfiable", &headers, b"");
        }
        Some(Ok(Some((a, b)))) => {
            headers.push(("Content-Range", format!("bytes {a}-{b}/{len}")));
            (206, "Partial Content", a, b - a + 1)
        }
        _ => (200, "OK", 0, len),
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {count}\r\nConnection: close\r\n\r\n"
    ));
    stream.write_all(head.as_bytes())?;
    if !head_only {
        f.seek(SeekFrom::Start(start))?;
        io::copy(&mut f.take(count), stream)?;
    }
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal HTTP client: status, headers (lowercase names), body.
    fn get(
        origin: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (u16, HashMap<String, String>, Vec<u8>) {
        get_method("GET", origin, path, headers)
    }

    fn get_method(
        method: &str,
        origin: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (u16, HashMap<String, String>, Vec<u8>) {
        let addr = origin.trim_start_matches("http://");
        let mut s = TcpStream::connect(addr).unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = vec![];
        s.read_to_end(&mut buf).unwrap();
        let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&buf[..split]).into_owned();
        let body = buf[split + 4..].to_vec();
        let mut lines = head.lines();
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let hs = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        (status, hs, body)
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
    }

    /// root/scene/scene.html, root/mock/style.css, root/mock/font.woff2,
    /// root/out/x.png, root/.hidden/x.css, root/link -> ../outside,
    /// outside/secret.txt
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("root");
        let outside = base.join("outside");
        for d in ["scene", "mock", "out", ".hidden", "sp ace"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("scene/scene.html"), "<html>scene</html>").unwrap();
        std::fs::write(root.join("mock/style.css"), "body{}").unwrap();
        std::fs::write(root.join("mock/font.woff2"), "wOF2").unwrap();
        std::fs::write(root.join("out/x.png"), "png").unwrap();
        std::fs::write(root.join(".hidden/x.css"), "x").unwrap();
        std::fs::write(root.join("sp ace/a b.js"), "1").unwrap();
        std::fs::write(outside.join("secret.txt"), "linked").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        Fixture {
            _dir: dir,
            root,
            outside,
        }
    }

    #[test]
    fn mime_matches_serve() {
        assert_eq!(mime(Path::new("a.HTML")), "text/html; charset=utf-8");
        assert_eq!(mime(Path::new("a.mjs")), "text/javascript");
        assert_eq!(mime(Path::new("a.woff2")), "font/woff2");
        assert_eq!(mime(Path::new("a.md")), "text/markdown; charset=utf-8");
        assert_eq!(mime(Path::new("a.bin")), "application/octet-stream");
        assert_eq!(mime(Path::new("noext")), "application/octet-stream");
    }

    #[test]
    fn skip_rules() {
        assert!(watched(Path::new("mock/style.css")));
        assert!(!watched(Path::new("node_modules/x/a.js")));
        assert!(!watched(Path::new("scene/out/still.png")));
        assert!(!watched(Path::new(".git/HEAD")));
        assert!(!watched(Path::new("a/.env")));
    }

    #[test]
    fn resolve_stays_in_root() {
        let root = Path::new("/r");
        assert_eq!(resolve(root, "/a/b.css"), Some(PathBuf::from("/r/a/b.css")));
        assert_eq!(
            resolve(root, "/a/../b.css"),
            Some(PathBuf::from("/r/b.css"))
        );
        assert_eq!(resolve(root, "/../etc/passwd"), None);
        assert_eq!(resolve(root, "/a/../../x"), None);
        assert_eq!(resolve(root, "/a\0b"), None);
    }

    #[test]
    fn percent_decoding_is_strict() {
        assert_eq!(percent_decode("/a%20b").as_deref(), Some("/a b"));
        assert_eq!(percent_decode("/%E2%9C%93").as_deref(), Some("/✓"));
        assert_eq!(percent_decode("/%zz"), None);
        assert_eq!(percent_decode("/%2"), None);
        assert_eq!(percent_decode("/%ff"), None);
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=50-500", 100), Ok(Some((50, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Err(()));
        assert_eq!(parse_range("bytes=0-1,5-6", 100), Ok(None));
        assert_eq!(parse_range("items=0-1", 100), Ok(None));
    }

    #[test]
    fn serves_files_with_types_and_cache_headers() {
        let fx = fixture();
        let s = SceneServer::start(&fx.root).unwrap();
        let (st, h, body) = get(&s.origin(), "/mock/style.css", &[]);
        assert_eq!(st, 200);
        assert_eq!(h["content-type"], "text/css");
        assert_eq!(h["cache-control"], "no-cache");
        assert_eq!(body, b"body{}");
        let (st, _, body) = get(&s.origin(), "/sp%20ace/a%20b.js?v=1#x", &[]);
        assert_eq!((st, body.as_slice()), (200, b"1".as_slice()));
        assert_eq!(get(&s.origin(), "/mock/missing.css", &[]).0, 404);
        assert_eq!(
            get(&s.origin(), "/mock", &[]).0,
            404,
            "directories aren't served"
        );
        assert_eq!(get(&s.origin(), "/%zz", &[]).0, 400);
        assert_eq!(get(&s.origin(), "/favicon.ico", &[]).0, 204);
        assert_eq!(
            get_method("POST", &s.origin(), "/mock/style.css", &[]).0,
            405
        );
        let (st, h, body) = get_method("HEAD", &s.origin(), "/mock/style.css", &[]);
        assert_eq!(
            (st, h["content-length"].as_str(), body.len()),
            (200, "6", 0)
        );
        let (st, h, body) = get(&s.origin(), "/mock/style.css", &[("Range", "bytes=1-2")]);
        assert_eq!(
            (st, h["content-range"].as_str(), body.as_slice()),
            (206, "bytes 1-2/6", b"od".as_slice())
        );
    }

    #[test]
    fn root_and_symlink_handling() {
        let fx = fixture();
        let s = SceneServer::start(&fx.root).unwrap();
        // Lexical containment: `..` can't climb out, even percent-encoded.
        assert_eq!(get(&s.origin(), "/../outside/secret.txt", &[]).0, 403);
        assert_eq!(
            get(&s.origin(), "/mock/%2e%2e/%2e%2e/outside/secret.txt", &[]).0,
            403
        );
        // A symlink inside the root is followed wherever it points.
        let (st, _, body) = get(&s.origin(), "/link/secret.txt", &[]);
        assert_eq!((st, body.as_slice()), (200, b"linked".as_slice()));
        assert!(fx.outside.join("secret.txt").exists());
    }

    #[test]
    fn reserved_paths_never_reach_files() {
        let fx = fixture();
        std::fs::create_dir_all(fx.root.join("__scenemux/control")).unwrap();
        std::fs::write(fx.root.join("__scenemux/control/health"), "file").unwrap();
        std::fs::write(fx.root.join("__scenemux/x.txt"), "file").unwrap();
        let s = SceneServer::start(&fx.root).unwrap();
        let (st, _, body) = get(&s.origin(), "/__scenemux/control/health", &[]);
        assert_eq!((st, body.as_slice()), (200, b"ok".as_slice()));
        assert_eq!(get(&s.origin(), "/__scenemux/x.txt", &[]).0, 404);
        assert_eq!(get(&s.origin(), "/__scenemux/control/nope", &[]).0, 404);
        // An unknown load id is still a scene path, but isn't recorded.
        assert_eq!(
            get(&s.origin(), "/__scenemux/load/999/mock/style.css", &[]).0,
            200
        );
    }

    #[test]
    fn control_handler() {
        let fx = fixture();
        let handler: ControlHandler = Arc::new(|r: &ControlRequest| {
            (r.name == "echo").then(|| ControlResponse {
                status: 200,
                content_type: "text/plain",
                body: format!("{} {}", r.method, r.query).into_bytes(),
            })
        });
        let s = SceneServer::start_with(&fx.root, Some(handler)).unwrap();
        let (st, _, body) = get_method("POST", &s.origin(), "/__scenemux/control/echo?a=1", &[]);
        assert_eq!((st, body.as_slice()), (200, b"POST a=1".as_slice()));
    }

    #[test]
    fn records_files_per_load() {
        let fx = fixture();
        let s = SceneServer::start(&fx.root).unwrap();
        let a = s.begin_load();
        let b = s.begin_load();
        let url = s.url(a, &fx.root.join("scene/scene.html")).unwrap();
        let path_a = url.trim_start_matches(&s.origin()).to_string();
        assert_eq!(
            path_a,
            format!("/__scenemux/load/{}/scene/scene.html", a.0)
        );
        assert_eq!(get(&s.origin(), &path_a, &[]).0, 200);
        let referer = url.clone();
        // Relative URL from the scene: stays under the load's prefix.
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/mock/style.css", a.0),
                &[]
            )
            .0,
            200
        );
        // Root-absolute URL: attributed through the Referer, and so is what
        // the stylesheet loads in turn.
        let css = format!("{}/mock/style.css", s.origin());
        assert_eq!(
            get(&s.origin(), "/mock/style.css", &[("Referer", &referer)]).0,
            200
        );
        assert_eq!(
            get(&s.origin(), "/mock/font.woff2", &[("Referer", &css)]).0,
            200
        );
        // Missing files are recorded separately; skipped directories aren't.
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/scene/gone.png", a.0),
                &[]
            )
            .0,
            404
        );
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/out/x.png", a.0),
                &[]
            )
            .0,
            200
        );
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/.hidden/x.css", a.0),
                &[]
            )
            .0,
            200
        );
        // Through the symlink: recorded at its real path.
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/link/secret.txt", a.0),
                &[]
            )
            .0,
            200
        );
        // Another load's request.
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/scene/scene.html", b.0),
                &[]
            )
            .0,
            200
        );
        // Unattributed.
        assert_eq!(get(&s.origin(), "/mock/font.woff2", &[]).0, 200);

        let fa = s.files(a).unwrap();
        let expect: BTreeSet<PathBuf> = [
            fx.root.join("scene/scene.html"),
            fx.root.join("mock/style.css"),
            fx.root.join("mock/font.woff2"),
            fx.outside.join("secret.txt"),
        ]
        .into_iter()
        .collect();
        assert_eq!(fa.files, expect);
        assert_eq!(
            fa.missing,
            [fx.root.join("scene/gone.png")].into_iter().collect()
        );
        let fb = s.end_load(b).unwrap();
        assert_eq!(
            fb.files,
            [fx.root.join("scene/scene.html")].into_iter().collect()
        );
        assert!(s.files(b).is_none());
        // Requests for an ended load aren't recorded anywhere.
        assert_eq!(
            get(
                &s.origin(),
                &format!("/__scenemux/load/{}/mock/style.css", b.0),
                &[]
            )
            .0,
            200
        );
        assert!(s.files(b).is_none());
    }

    #[test]
    fn url_rejects_files_outside_root() {
        let fx = fixture();
        let s = SceneServer::start(&fx.root).unwrap();
        let l = s.begin_load();
        assert!(s.url(l, &fx.outside.join("secret.txt")).is_err());
        let u = s.url(l, &fx.root.join("sp ace/a b.js")).unwrap();
        assert!(u.ends_with("/sp%20ace/a%20b.js"), "{u}");
    }

    #[test]
    fn drop_stops_the_server() {
        let fx = fixture();
        let s = SceneServer::start(&fx.root).unwrap();
        let addr = s.addr;
        drop(s);
        // Either refused, or accepted by nothing and closed.
        if let Ok(mut c) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
            let _ = c.write_all(b"GET / HTTP/1.1\r\n\r\n");
            let mut buf = vec![];
            let _ = c.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = c.read_to_end(&mut buf);
            assert!(buf.is_empty());
        }
    }
}
