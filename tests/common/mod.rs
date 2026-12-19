//! Fake servers for the end-to-end tests: an FTP server and two proxies, all on
//! loopback. The proxies rewrite the host name `ftp.test` to 127.0.0.1, so a test
//! that dials `ftp.test` can only succeed by really going through the proxy.

#![allow(dead_code)]

use ftp_uploader::proxy::base64;
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ftpu-e2e-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn file(&self, name: &str, contents: &[u8]) -> String {
        let p = self.0.join(name);
        std::fs::write(&p, contents).unwrap();
        p.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------- FTP server

pub struct FakeFtp {
    pub port: u16,
    pub files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    pub dirs: Arc<Mutex<BTreeSet<String>>>,
    pub log: Arc<Mutex<Vec<String>>>,
}

pub const USER: &str = "tester";
pub const PASS: &str = "s3cret";

pub fn spawn_ftp() -> FakeFtp {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ftp = FakeFtp {
        port,
        files: Arc::default(),
        dirs: Arc::new(Mutex::new(BTreeSet::from(["/".to_string()]))),
        log: Arc::default(),
    };
    let (files, dirs, log) = (ftp.files.clone(), ftp.dirs.clone(), ftp.log.clone());
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let (files, dirs, log) = (files.clone(), dirs.clone(), log.clone());
            thread::spawn(move || {
                let _ = ftp_session(conn, files, dirs, log);
            });
        }
    });
    ftp
}

fn resolve(cwd: &str, arg: &str) -> String {
    let joined = if arg.starts_with('/') {
        arg.to_string()
    } else if cwd == "/" {
        format!("/{arg}")
    } else {
        format!("{cwd}/{arg}")
    };
    let trimmed = joined.trim_end_matches('/');
    if trimmed.is_empty() { "/".into() } else { trimmed.into() }
}

fn ftp_session(
    stream: TcpStream,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    dirs: Arc<Mutex<BTreeSet<String>>>,
    log: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut out = stream;
    out.write_all(b"220 fake ftp ready\r\n")?;
    let (mut cwd, mut user_ok) = ("/".to_string(), false);
    let mut pasv: Option<TcpListener> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let text = line.trim_end().to_string();
        let (cmd, arg) = text.split_once(' ').unwrap_or((text.as_str(), ""));
        let cmd = cmd.to_ascii_uppercase();
        log.lock().unwrap().push(if cmd == "PASS" { "PASS ***".into() } else { text.clone() });
        let reply: String = match cmd.as_str() {
            "USER" => {
                user_ok = arg == USER;
                "331 password please".into()
            }
            "PASS" if user_ok && arg == PASS => "230 logged in".into(),
            "PASS" => "530 Login incorrect.".into(),
            "TYPE" => "200 type set".into(),
            "CWD" => {
                let path = resolve(&cwd, arg);
                if dirs.lock().unwrap().contains(&path) {
                    cwd = path;
                    "250 directory changed".into()
                } else {
                    "550 no such directory".into()
                }
            }
            "MKD" => {
                let path = resolve(&cwd, arg);
                let parent = path.rsplit_once('/').map(|(p, _)| if p.is_empty() { "/" } else { p }).unwrap_or("/");
                let mut d = dirs.lock().unwrap();
                if d.contains(parent) {
                    d.insert(path);
                    "257 directory created".into()
                } else {
                    "550 parent missing".into()
                }
            }
            "PASV" => {
                let l = TcpListener::bind("127.0.0.1:0")?;
                let p = l.local_addr()?.port();
                pasv = Some(l);
                format!("227 Entering Passive Mode (127,0,0,1,{},{})", p / 256, p % 256)
            }
            "STOR" => {
                let listener = pasv.take();
                if arg.starts_with("denied") {
                    "550 permission denied".into()
                } else if let Some(l) = listener {
                    let (mut data, _) = l.accept()?;
                    out.write_all(b"150 ready for data\r\n")?;
                    let mut body = Vec::new();
                    data.read_to_end(&mut body)?;
                    let key = if cwd == "/" { format!("/{arg}") } else { format!("{cwd}/{arg}") };
                    files.lock().unwrap().insert(key, body);
                    "226 transfer complete".into()
                } else {
                    "425 use PASV first".into()
                }
            }
            "QUIT" => {
                out.write_all(b"221 bye\r\n")?;
                return Ok(());
            }
            _ => "502 not implemented".into(),
        };
        out.write_all(format!("{reply}\r\n").as_bytes())?;
    }
}

// ------------------------------------------------------------------- proxies

pub struct FakeProxy {
    pub port: u16,
    /// `host:port` of every tunnel the proxy opened, in order.
    pub tunnels: Arc<Mutex<Vec<String>>>,
}

fn target_addr(host: &str) -> &str {
    if host == "ftp.test" { "127.0.0.1" } else { host }
}

fn pipe(client: TcpStream, target: TcpStream) {
    let (mut c1, mut t1) = (client.try_clone().unwrap(), target.try_clone().unwrap());
    let (mut c2, mut t2) = (client, target);
    thread::spawn(move || {
        let _ = std::io::copy(&mut c1, &mut t1);
        let _ = t1.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut t2, &mut c2);
    let _ = c2.shutdown(Shutdown::Write);
}

pub fn spawn_socks5(creds: Option<(&'static str, &'static str)>) -> FakeProxy {
    spawn_proxy(move |c, tunnels| socks5_session(c, creds, tunnels))
}

pub fn spawn_http_connect(creds: Option<(&'static str, &'static str)>) -> FakeProxy {
    spawn_proxy(move |c, tunnels| http_session(c, creds, tunnels))
}

fn spawn_proxy<F>(handler: F) -> FakeProxy
where
    F: Fn(TcpStream, Arc<Mutex<Vec<String>>>) -> std::io::Result<()> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let tunnels: Arc<Mutex<Vec<String>>> = Arc::default();
    let handler = Arc::new(handler);
    let t = tunnels.clone();
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let (handler, t) = (handler.clone(), t.clone());
            thread::spawn(move || {
                let _ = handler(conn, t);
            });
        }
    });
    FakeProxy { port, tunnels }
}

fn socks5_session(
    mut c: TcpStream,
    creds: Option<(&str, &str)>,
    tunnels: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let mut h = [0u8; 2];
    c.read_exact(&mut h)?;
    let mut methods = vec![0u8; h[1] as usize];
    c.read_exact(&mut methods)?;
    match creds {
        Some((u, p)) => {
            if !methods.contains(&2) {
                return c.write_all(&[5, 0xFF]);
            }
            c.write_all(&[5, 2])?;
            let mut v = [0u8; 2];
            c.read_exact(&mut v)?;
            let mut user = vec![0u8; v[1] as usize];
            c.read_exact(&mut user)?;
            let mut pl = [0u8; 1];
            c.read_exact(&mut pl)?;
            let mut pass = vec![0u8; pl[0] as usize];
            c.read_exact(&mut pass)?;
            if user == u.as_bytes() && pass == p.as_bytes() {
                c.write_all(&[1, 0])?;
            } else {
                return c.write_all(&[1, 1]);
            }
        }
        None => c.write_all(&[5, 0])?,
    }
    let mut req = [0u8; 4];
    c.read_exact(&mut req)?;
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            c.read_exact(&mut a)?;
            Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut l = [0u8; 1];
            c.read_exact(&mut l)?;
            let mut d = vec![0u8; l[0] as usize];
            c.read_exact(&mut d)?;
            String::from_utf8(d).unwrap()
        }
        _ => return c.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0]),
    };
    let mut pb = [0u8; 2];
    c.read_exact(&mut pb)?;
    let port = u16::from_be_bytes(pb);
    tunnels.lock().unwrap().push(format!("{host}:{port}"));
    let target = match TcpStream::connect((target_addr(&host), port)) {
        Ok(t) => t,
        Err(_) => return c.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]),
    };
    c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
    pipe(c, target);
    Ok(())
}

fn http_session(
    mut c: TcpStream,
    creds: Option<(&str, &str)>,
    tunnels: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if c.read(&mut b)? == 0 {
            return Ok(());
        }
        head.push(b[0]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let first = text.lines().next().unwrap_or("");
    let target = first.split_whitespace().nth(1).unwrap_or("").to_string();
    if let Some((u, p)) = creds {
        let want = format!("Proxy-Authorization: Basic {}", base64(format!("{u}:{p}").as_bytes()));
        if !text.lines().any(|l| l == want) {
            return c.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n");
        }
    }
    let (host, port) = target.rsplit_once(':').unwrap_or((&target, "0"));
    let port: u16 = port.parse().unwrap_or(0);
    tunnels.lock().unwrap().push(format!("{host}:{port}"));
    let upstream = match TcpStream::connect((target_addr(host), port)) {
        Ok(t) => t,
        Err(_) => return c.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n"),
    };
    c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    pipe(c, upstream);
    Ok(())
}
