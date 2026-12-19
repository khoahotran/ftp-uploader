//! A small plain-FTP client: login, `CWD`/`MKD`, passive-mode `STOR`.
//!
//! It is written by hand (rather than using an FTP crate) because the control
//! connection *and* every passive data connection must go through the proxy.

use crate::proxy::{open_stream, ProxyOptions};
use crate::uploader::FtpClient;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub secure: bool,
    /// An *active* proxy, or `None` for a direct connection.
    pub proxy: Option<ProxyOptions>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub code: u16,
    pub text: String,
}

impl Reply {
    fn class(&self) -> u16 {
        self.code / 100
    }
    fn line(&self) -> String {
        format!("{} {}", self.code, self.text)
    }
}

pub struct Ftp {
    host: String,
    proxy: Option<ProxyOptions>,
    control: BufReader<TcpStream>,
}

pub fn connect(opts: &ConnectOptions) -> Result<Ftp, String> {
    if opts.secure {
        return Err("FTPS (secure: true) is not supported; this tool speaks plain FTP only".into());
    }
    let stream = open_stream(opts.proxy.as_ref(), &opts.host, opts.port, TIMEOUT)
        .map_err(|e| format!("Cannot connect to {}:{}: {e}", opts.host, opts.port))?;
    stream.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;

    let mut ftp = Ftp {
        host: opts.host.clone(),
        proxy: opts.proxy.clone(),
        control: BufReader::new(stream),
    };
    let greeting = ftp.read_reply()?;
    if greeting.class() != 2 {
        return Err(format!("Server refused the connection: {}", greeting.line()));
    }
    let user = ftp.command(&format!("USER {}", opts.user))?;
    match user.class() {
        2 => {}
        3 => {
            let pass = ftp.command(&format!("PASS {}", opts.password))?;
            if pass.class() != 2 {
                return Err(format!("Login failed: {}", pass.line()));
            }
        }
        _ => return Err(format!("Login failed: {}", user.line())),
    }
    ftp.expect_2xx("TYPE I")?;
    Ok(ftp)
}

impl Ftp {
    fn read_reply(&mut self) -> Result<Reply, String> {
        let mut text = String::new();
        let mut code = 0u16;
        loop {
            let mut raw = Vec::new();
            let n = self
                .control
                .read_until(b'\n', &mut raw)
                .map_err(|e| format!("Lost the connection to the server: {e}"))?;
            if n == 0 {
                return Err("The server closed the connection".into());
            }
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches(['\r', '\n']);
            if !text.is_empty() {
                text.push('\n');
            }
            if code == 0 {
                let digits = line.get(..3).and_then(|d| d.parse::<u16>().ok());
                let Some(c) = digits else {
                    return Err(format!("Unexpected reply from the server: {line}"));
                };
                code = c;
                let multiline = line.as_bytes().get(3) == Some(&b'-');
                text.push_str(line.get(4..).unwrap_or(""));
                if !multiline {
                    break;
                }
            } else {
                // A multi-line reply ends with "<code> <text>".
                let is_last = line.len() >= 4
                    && line.starts_with(&code.to_string())
                    && line.as_bytes()[3] == b' ';
                text.push_str(if is_last { &line[4..] } else { line });
                if is_last {
                    break;
                }
            }
        }
        Ok(Reply { code, text })
    }

    fn command(&mut self, cmd: &str) -> Result<Reply, String> {
        if cmd.contains(['\r', '\n']) {
            return Err("FTP commands cannot contain line breaks".into());
        }
        let stream = self.control.get_mut();
        stream
            .write_all(format!("{cmd}\r\n").as_bytes())
            .map_err(|e| format!("Lost the connection to the server: {e}"))?;
        self.read_reply()
    }

    fn expect_2xx(&mut self, cmd: &str) -> Result<Reply, String> {
        let reply = self.command(cmd)?;
        if reply.class() == 2 {
            Ok(reply)
        } else {
            let name = cmd.split(' ').next().unwrap_or(cmd);
            Err(format!("{name} failed: {}", reply.line()))
        }
    }

    /// Tell the server we are done. Errors are irrelevant at that point.
    pub fn quit(&mut self) {
        let _ = self.command("QUIT");
        let _ = self.control.get_ref().shutdown(Shutdown::Both);
    }
}

impl FtpClient for Ftp {
    fn ensure_dir(&mut self, dir: &str) -> Result<(), String> {
        let dir = dir.trim();
        if dir.is_empty() || dir == "." {
            return Ok(());
        }
        if self.command(&format!("CWD {dir}"))?.class() == 2 {
            return Ok(());
        }
        // Walk the path one component at a time, creating what is missing.
        if dir.starts_with('/') {
            self.expect_2xx("CWD /")?;
        }
        for part in dir.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if self.command(&format!("CWD {part}"))?.class() != 2 {
                self.expect_2xx(&format!("MKD {part}"))
                    .map_err(|e| format!("Cannot create remote directory {dir}: {e}"))?;
                self.expect_2xx(&format!("CWD {part}"))?;
            }
        }
        Ok(())
    }

    fn upload_from(&mut self, local: &Path, name: &str) -> Result<(), String> {
        let mut file =
            File::open(local).map_err(|e| format!("Cannot read {}: {e}", local.display()))?;

        let pasv = self.expect_2xx("PASV")?;
        let (pasv_host, port) = parse_pasv(&pasv.text)?;
        // Servers behind NAT often announce their private address; the control
        // host is the one we know is reachable.
        let host = if is_unroutable(&pasv_host) { self.host.clone() } else { pasv_host };
        let mut data = open_stream(self.proxy.as_ref(), &host, port, TIMEOUT)
            .map_err(|e| format!("Cannot open the data connection to {host}:{port}: {e}"))?;
        let _ = data.set_read_timeout(Some(TIMEOUT));
        let _ = data.set_write_timeout(Some(TIMEOUT));

        let start = self.command(&format!("STOR {name}"))?;
        if start.class() != 1 {
            return Err(format!("STOR failed: {}", start.line()));
        }
        let copied = io::copy(&mut file, &mut data).and_then(|_| data.flush());
        let _ = data.shutdown(Shutdown::Write);
        drop(data);
        copied.map_err(|e| format!("Upload interrupted: {e}"))?;

        let done = self.read_reply()?;
        if done.class() == 2 {
            Ok(())
        } else {
            Err(format!("Upload failed: {}", done.line()))
        }
    }
}

fn is_unroutable(host: &str) -> bool {
    match host.parse::<Ipv4Addr>() {
        Ok(ip) => ip.is_private() || ip.is_loopback() || ip.is_unspecified() || ip.is_link_local(),
        Err(_) => false,
    }
}

/// Extract `(host, port)` from a `227` reply such as
/// `Entering Passive Mode (192,168,0,5,200,10)`.
pub fn parse_pasv(text: &str) -> Result<(String, u16), String> {
    let bad = || format!("Can't parse PASV response: {text}");
    let mut run = String::new();
    // Look at every maximal run of digits and commas; the first with six numbers wins.
    for ch in text.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || ch == ',' {
            run.push(ch);
            continue;
        }
        let parts: Vec<&str> = run.split(',').collect();
        if parts.len() == 6 {
            let nums: Option<Vec<u16>> = parts.iter().map(|p| p.parse().ok()).collect();
            if let Some(n) = nums.filter(|n| n.iter().all(|&v| v <= 255)) {
                let port = n[4] * 256 + n[5];
                return Ok((format!("{}.{}.{}.{}", n[0], n[1], n[2], n[3]), port));
            }
        }
        run.clear();
    }
    Err(bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pasv_extracts_host_and_port() {
        let got = parse_pasv("Entering Passive Mode (192,168,0,5,200,10)").unwrap();
        assert_eq!(got, ("192.168.0.5".to_string(), 200 * 256 + 10));
    }

    #[test]
    fn parse_pasv_accepts_a_bare_tuple() {
        assert_eq!(parse_pasv("1,2,3,4,0,21").unwrap(), ("1.2.3.4".to_string(), 21));
    }

    #[test]
    fn parse_pasv_rejects_garbage() {
        for bad in ["", "Entering Passive Mode", "1,2,3,4,5", "1,2,3,4,5,6,7", "300,2,3,4,0,21", "1,2,3,4,0,300"] {
            assert!(parse_pasv(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn private_and_unspecified_addresses_are_unroutable() {
        for h in ["10.0.0.5", "192.168.1.9", "172.16.3.3", "127.0.0.1", "0.0.0.0", "169.254.1.1"] {
            assert!(is_unroutable(h), "{h}");
        }
        for h in ["8.8.8.8", "ftp.example.com", "203.0.113.7"] {
            assert!(!is_unroutable(h), "{h}");
        }
    }

    #[test]
    fn ftps_is_refused_up_front() {
        let opts = ConnectOptions {
            host: "h".into(),
            port: 21,
            user: "u".into(),
            password: "p".into(),
            secure: true,
            proxy: None,
        };
        assert!(connect(&opts).err().unwrap().contains("FTPS"));
    }
}
