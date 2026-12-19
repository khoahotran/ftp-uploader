//! Proxy support: SOCKS5 and HTTP `CONNECT` tunnels, plus `--proxy` URL parsing.
//!
//! Both handshakes are written against `Read + Write` so they can be tested
//! without a real proxy. After a successful handshake the stream is a plain
//! byte pipe to the target, exactly like a direct TCP connection.

use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Socks5,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyOptions {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub password: Option<String>,
}

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Other, msg.into())
}

/// Parse `[scheme://][user:pass@]host:port`. The scheme defaults to `socks5`;
/// `socks5`, `socks5h` and `http` are accepted. Credentials are percent-decoded.
pub fn parse_proxy_url(url: &str) -> Result<ProxyOptions, String> {
    let bad = || format!("Invalid proxy URL: {}", redact(url));
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => ("socks5".to_string(), url),
    };
    let kind = match scheme.as_str() {
        "socks5" | "socks5h" => ProxyKind::Socks5,
        "http" => ProxyKind::Http,
        _ => return Err(bad()),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (host, port_text) = if let Some(inner) = hostport.strip_prefix('[') {
        let (h, after) = inner.split_once(']').ok_or_else(bad)?;
        (h, after.strip_prefix(':').ok_or_else(bad)?)
    } else {
        hostport.rsplit_once(':').ok_or_else(bad)?
    };
    let port: u16 = port_text.parse().map_err(|_| bad())?;
    if host.is_empty() || port == 0 {
        return Err(bad());
    }
    let (mut user, mut password) = (None, None);
    if let Some(info) = userinfo {
        let (u, p) = match info.split_once(':') {
            Some((u, p)) => (u, Some(p)),
            None => (info, None),
        };
        if !u.is_empty() {
            user = Some(percent_decode(u).ok_or_else(bad)?);
        }
        if let Some(p) = p.filter(|p| !p.is_empty()) {
            password = Some(percent_decode(p).ok_or_else(bad)?);
        }
    }
    Ok(ProxyOptions {
        kind,
        host: host.to_string(),
        port,
        user,
        password,
    })
}

/// Hide `user:password@` so error messages cannot leak credentials.
fn redact(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (format!("{s}://"), r),
        None => (String::new(), url),
    };
    match rest.rsplit_once('@') {
        Some((_, host)) => format!("{scheme}***@{host}"),
        None => url.to_string(),
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Standard base64 with padding (only needed for HTTP Basic proxy auth).
pub fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Open a TCP connection with a connect timeout, trying every resolved address.
pub fn dial(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let mut last = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| other(format!("cannot resolve host {host}"))))
}

/// Connect to `host:port`, directly or through `proxy` when one is given.
pub fn open_stream(
    proxy: Option<&ProxyOptions>,
    host: &str,
    port: u16,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let Some(p) = proxy else {
        return dial(host, port, timeout);
    };
    let mut stream = dial(&p.host, p.port, timeout)
        .map_err(|e| other(format!("Cannot reach proxy {}:{}: {e}", p.host, p.port)))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    match p.kind {
        ProxyKind::Socks5 => socks5_handshake(&mut stream, p, host, port)?,
        ProxyKind::Http => http_connect_handshake(&mut stream, p, host, port)?,
    }
    Ok(stream)
}

fn socks_reply_text(code: u8) -> &'static str {
    match code {
        1 => "general failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown error",
    }
}

/// RFC 1928 CONNECT, with RFC 1929 username/password auth when credentials are set.
pub fn socks5_handshake<S: Read + Write>(
    s: &mut S,
    p: &ProxyOptions,
    host: &str,
    port: u16,
) -> io::Result<()> {
    let has_auth = p.user.is_some();
    if has_auth {
        s.write_all(&[5, 2, 0, 2])?;
    } else {
        s.write_all(&[5, 1, 0])?;
    }
    let mut choice = [0u8; 2];
    s.read_exact(&mut choice)?;
    if choice[0] != 5 {
        return Err(other("Proxy is not a SOCKS5 server"));
    }
    match choice[1] {
        0 => {}
        2 if has_auth => {
            let user = p.user.as_deref().unwrap_or("").as_bytes();
            let pass = p.password.as_deref().unwrap_or("").as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err(other("SOCKS5 credentials are longer than 255 bytes"));
            }
            let mut auth = vec![1, user.len() as u8];
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            s.write_all(&auth)?;
            let mut verdict = [0u8; 2];
            s.read_exact(&mut verdict)?;
            if verdict[1] != 0 {
                return Err(other("SOCKS5 proxy rejected the username/password"));
            }
        }
        2 => return Err(other("SOCKS5 proxy requires a username and password")),
        0xFF => return Err(other("SOCKS5 proxy accepts none of the offered auth methods")),
        m => return Err(other(format!("SOCKS5 proxy chose unsupported auth method {m}"))),
    }

    let mut req = vec![5, 1, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => {
            req.push(1);
            req.extend_from_slice(&a.octets());
        }
        Ok(IpAddr::V6(a)) => {
            req.push(4);
            req.extend_from_slice(&a.octets());
        }
        Err(_) => {
            if host.len() > 255 {
                return Err(other("Host name is longer than 255 bytes"));
            }
            req.push(3);
            req.push(host.len() as u8);
            req.extend_from_slice(host.as_bytes());
        }
    }
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req)?;

    let mut head = [0u8; 4];
    s.read_exact(&mut head)?;
    if head[0] != 5 {
        return Err(other("Proxy is not a SOCKS5 server"));
    }
    if head[1] != 0 {
        return Err(other(format!(
            "SOCKS5 connect to {host}:{port} failed: {}",
            socks_reply_text(head[1])
        )));
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len)?;
            usize::from(len[0])
        }
        _ => return Err(other("SOCKS5 proxy sent an unknown address type")),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest)
}

/// HTTP `CONNECT host:port`. The response is read one byte at a time and only up
/// to the blank line, so bytes the server sends right behind it (an FTP `220`
/// greeting, for instance) stay unread on the stream for the caller.
pub fn http_connect_handshake<S: Read + Write>(
    s: &mut S,
    p: &ProxyOptions,
    host: &str,
    port: u16,
) -> io::Result<()> {
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(user) = &p.user {
        let cred = format!("{user}:{}", p.password.as_deref().unwrap_or(""));
        req.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64(cred.as_bytes())));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes())?;

    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte)? == 0 {
            return Err(other("Proxy connection closed before CONNECT completed"));
        }
        header.push(byte[0]);
        if header.len() > 16 * 1024 {
            return Err(other("Proxy CONNECT response header is too large"));
        }
    }
    let text = String::from_utf8_lossy(&header);
    let status_line = text.lines().next().unwrap_or("");
    let ok = status_line.starts_with("HTTP/") && status_line.split_whitespace().nth(1) == Some("200");
    if ok {
        Ok(())
    } else {
        Err(other(format!("Proxy CONNECT failed: {status_line}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parses_a_full_socks5_url_with_auth() {
        let p = parse_proxy_url("socks5://puser:ppass@proxy.corp:1080").unwrap();
        assert_eq!(
            p,
            ProxyOptions {
                kind: ProxyKind::Socks5,
                host: "proxy.corp".into(),
                port: 1080,
                user: Some("puser".into()),
                password: Some("ppass".into()),
            }
        );
    }

    #[test]
    fn parses_a_socks5_url_without_auth() {
        let p = parse_proxy_url("socks5://proxy.corp:1080").unwrap();
        assert_eq!((p.user, p.password), (None, None));
    }

    #[test]
    fn defaults_the_scheme_to_socks5() {
        let p = parse_proxy_url("proxy.corp:1080").unwrap();
        assert_eq!((p.kind, p.host.as_str(), p.port), (ProxyKind::Socks5, "proxy.corp", 1080));
    }

    #[test]
    fn parses_http_urls() {
        let p = parse_proxy_url("http://u:p@proxy.corp:8080").unwrap();
        assert_eq!((p.kind, p.user.as_deref(), p.password.as_deref()), (ProxyKind::Http, Some("u"), Some("p")));
    }

    #[test]
    fn decodes_credentials() {
        let p = parse_proxy_url("socks5://us%40er:p%3Ass@h:1").unwrap();
        assert_eq!((p.user.as_deref(), p.password.as_deref()), (Some("us@er"), Some("p:ss")));
    }

    #[test]
    fn password_may_contain_an_at_sign() {
        let p = parse_proxy_url("socks5://u:p@ss@h:1").unwrap();
        assert_eq!((p.host.as_str(), p.password.as_deref()), ("h", Some("p@ss")));
    }

    #[test]
    fn parses_bracketed_ipv6() {
        let p = parse_proxy_url("socks5://[::1]:1080").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("::1", 1080));
    }

    #[test]
    fn rejects_bad_input() {
        for bad in ["socks5://proxy.corp", "socks5://:1080", "socks5://h:0", "socks5://h:99999", "ftp://h:21", "garbage", "", "socks5://h:1%zz@x:2"] {
            assert!(parse_proxy_url(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn error_messages_hide_credentials() {
        let e = parse_proxy_url("ftp://user:hunter2@proxy.corp:1080").unwrap_err();
        assert_eq!(e, "Invalid proxy URL: ftp://***@proxy.corp:1080");
        assert!(!parse_proxy_url("socks5://u:hunter2@h").unwrap_err().contains("hunter2"));
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, want) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy"), ("puser:ppass", "cHVzZXI6cHBhc3M=")] {
            assert_eq!(base64(input.as_bytes()), want);
        }
    }

    /// A scripted stream: reads come from `input`, writes are collected.
    struct Script {
        input: Cursor<Vec<u8>>,
        written: Vec<u8>,
    }
    impl Script {
        fn new(input: &[u8]) -> Self {
            Script { input: Cursor::new(input.to_vec()), written: Vec::new() }
        }
    }
    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for Script {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn opts(user: Option<&str>) -> ProxyOptions {
        ProxyOptions {
            kind: ProxyKind::Socks5,
            host: "p".into(),
            port: 1,
            user: user.map(String::from),
            password: user.map(|_| "pw".to_string()),
        }
    }

    #[test]
    fn socks5_sends_a_domain_request_without_auth() {
        // no-auth choice, then success reply with an IPv4 bound address
        let mut s = Script::new(&[5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        socks5_handshake(&mut s, &opts(None), "ftp.example.com", 21).unwrap();
        let mut want = vec![5, 1, 0, 5, 1, 0, 3, 15];
        want.extend_from_slice(b"ftp.example.com");
        want.extend_from_slice(&[0, 21]);
        assert_eq!(s.written, want);
    }

    #[test]
    fn socks5_uses_an_ipv4_address_type_for_ip_literals() {
        let mut s = Script::new(&[5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        socks5_handshake(&mut s, &opts(None), "10.1.2.3", 2121).unwrap();
        assert_eq!(&s.written[3..], &[5, 1, 0, 1, 10, 1, 2, 3, 0x08, 0x49]);
    }

    #[test]
    fn socks5_authenticates_with_username_and_password() {
        let mut s = Script::new(&[5, 2, 1, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        socks5_handshake(&mut s, &opts(Some("bob")), "h", 21).unwrap();
        assert_eq!(&s.written[..4], &[5, 2, 0, 2]);
        assert_eq!(&s.written[4..11], &[1, 3, b'b', b'o', b'b', 2, b'p']);
    }

    #[test]
    fn socks5_reports_rejected_credentials() {
        let mut s = Script::new(&[5, 2, 1, 1]);
        let e = socks5_handshake(&mut s, &opts(Some("bob")), "h", 21).unwrap_err();
        assert!(e.to_string().contains("rejected"), "{e}");
    }

    #[test]
    fn socks5_reports_a_refused_connection() {
        let mut s = Script::new(&[5, 0, 5, 5, 0, 1, 0, 0, 0, 0, 0, 0]);
        let e = socks5_handshake(&mut s, &opts(None), "h", 21).unwrap_err();
        assert!(e.to_string().contains("connection refused"), "{e}");
    }

    #[test]
    fn socks5_rejects_a_non_socks_peer() {
        let mut s = Script::new(b"HT");
        assert!(socks5_handshake(&mut s, &opts(None), "h", 21).is_err());
    }

    #[test]
    fn http_connect_sends_basic_auth_when_credentials_are_set() {
        let mut s = Script::new(b"HTTP/1.1 200 OK\r\n\r\n");
        let mut p = opts(Some("puser"));
        p.kind = ProxyKind::Http;
        p.password = Some("ppass".into());
        http_connect_handshake(&mut s, &p, "ftp.example.com", 21).unwrap();
        let sent = String::from_utf8(s.written).unwrap();
        assert!(sent.starts_with("CONNECT ftp.example.com:21 HTTP/1.1\r\nHost: ftp.example.com:21\r\n"));
        assert!(sent.contains("Proxy-Authorization: Basic cHVzZXI6cHBhc3M=\r\n"));
        assert!(sent.ends_with("\r\n\r\n"));
    }

    #[test]
    fn http_connect_rejects_a_non_200_response() {
        let mut s = Script::new(b"HTTP/1.1 403 Forbidden\r\n\r\n");
        let e = http_connect_handshake(&mut s, &opts(None), "h", 21).unwrap_err();
        assert_eq!(e.to_string(), "Proxy CONNECT failed: HTTP/1.1 403 Forbidden");
    }

    #[test]
    fn http_connect_fails_when_the_proxy_hangs_up() {
        let mut s = Script::new(b"HTTP/1.1 200 OK\r\n");
        assert!(http_connect_handshake(&mut s, &opts(None), "h", 21).is_err());
    }

    #[test]
    fn http_connect_leaves_trailing_bytes_unread() {
        // The proxy writes the 200 and the server's first line in one packet.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = c.read(&mut buf).unwrap();
            c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n220 hello\r\n").unwrap();
        });
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        http_connect_handshake(&mut stream, &opts(None), "h", 21).unwrap();
        let mut rest = String::new();
        stream.read_to_string(&mut rest).unwrap();
        server.join().unwrap();
        assert_eq!(rest, "220 hello\r\n");
    }
}
