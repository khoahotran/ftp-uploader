//! End-to-end: the real client against fake FTP and proxy servers on loopback.

mod common;

use common::*;
use ftp_uploader::ftp::{connect, ConnectOptions, Ftp};
use ftp_uploader::proxy::{ProxyKind, ProxyOptions};
use ftp_uploader::uploader::{upload_files, UploadResult};

fn options(host: &str, port: u16, proxy: Option<ProxyOptions>) -> ConnectOptions {
    ConnectOptions {
        host: host.into(),
        port,
        user: USER.into(),
        password: PASS.into(),
        secure: false,
        proxy,
    }
}

fn proxy(kind: ProxyKind, port: u16, creds: Option<(&str, &str)>) -> ProxyOptions {
    ProxyOptions {
        kind,
        host: "127.0.0.1".into(),
        port,
        user: creds.map(|c| c.0.into()),
        password: creds.map(|c| c.1.into()),
    }
}

fn connected(ftp: &FakeFtp) -> Ftp {
    connect(&options("127.0.0.1", ftp.port, None)).unwrap()
}

fn text(files: &std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>, key: &str) -> String {
    String::from_utf8(files.lock().unwrap().get(key).cloned().unwrap_or_default()).unwrap()
}

#[test]
fn uploads_files_and_creates_nested_remote_directories() {
    let ftp = spawn_ftp();
    let t = TempDir::new();
    let paths = vec![t.file("a.txt", b"alpha"), t.file("b.txt", b"beta")];
    let mut client = connected(&ftp);
    let results = upload_files(&mut client, &paths, "/images/2026").unwrap();
    client.quit();

    assert!(results.iter().all(UploadResult::is_ok), "{results:?}");
    assert_eq!(results[0].outcome, Ok("/images/2026/a.txt".to_string()));
    assert_eq!(text(&ftp.files, "/images/2026/a.txt"), "alpha");
    assert_eq!(text(&ftp.files, "/images/2026/b.txt"), "beta");
    let dirs = ftp.dirs.lock().unwrap();
    assert!(dirs.contains("/images") && dirs.contains("/images/2026"));
}

#[test]
fn an_existing_directory_is_entered_without_creating_anything() {
    let ftp = spawn_ftp();
    ftp.dirs.lock().unwrap().insert("/images".into());
    let t = TempDir::new();
    let mut client = connected(&ftp);
    upload_files(&mut client, &[t.file("a.txt", b"x")], "/images").unwrap();
    client.quit();
    assert!(!ftp.log.lock().unwrap().iter().any(|l| l.starts_with("MKD")));
    assert_eq!(text(&ftp.files, "/images/a.txt"), "x");
}

#[test]
fn a_large_file_arrives_intact() {
    let ftp = spawn_ftp();
    let t = TempDir::new();
    let body: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
    let mut client = connected(&ftp);
    let r = upload_files(&mut client, &[t.file("big.bin", &body)], "/").unwrap();
    client.quit();
    assert!(r[0].is_ok(), "{r:?}");
    assert_eq!(ftp.files.lock().unwrap().get("/big.bin").unwrap(), &body);
}

#[test]
fn a_server_rejection_fails_one_file_and_the_batch_continues() {
    let ftp = spawn_ftp();
    let t = TempDir::new();
    let paths = vec![t.file("denied.txt", b"no"), t.file("ok.txt", b"yes")];
    let mut client = connected(&ftp);
    let r = upload_files(&mut client, &paths, "/").unwrap();
    client.quit();
    assert_eq!(r[0].outcome, Err("STOR failed: 550 permission denied".to_string()));
    assert!(r[1].is_ok());
    assert_eq!(text(&ftp.files, "/ok.txt"), "yes");
}

#[test]
fn a_wrong_password_is_a_login_error() {
    let ftp = spawn_ftp();
    let mut o = options("127.0.0.1", ftp.port, None);
    o.password = "wrong".into();
    let err = connect(&o).err().expect("login must fail");
    assert_eq!(err, "Login failed: 530 Login incorrect.");
}

#[test]
fn nothing_listening_is_a_clear_connect_error() {
    let err = connect(&options("127.0.0.1", 1, None)).err().unwrap();
    assert!(err.starts_with("Cannot connect to 127.0.0.1:1"), "{err}");
}

fn through_proxy(kind: ProxyKind, spawn: fn(Option<(&'static str, &'static str)>) -> FakeProxy, creds: Option<(&'static str, &'static str)>) {
    let ftp = spawn_ftp();
    let px = spawn(creds);
    let t = TempDir::new();
    // `ftp.test` does not resolve: only the proxy can reach the server.
    let mut client = connect(&options("ftp.test", ftp.port, Some(proxy(kind, px.port, creds)))).unwrap();
    let r = upload_files(&mut client, &[t.file("p.txt", b"via proxy")], "/up").unwrap();
    client.quit();

    assert!(r[0].is_ok(), "{r:?}");
    assert_eq!(text(&ftp.files, "/up/p.txt"), "via proxy");
    let tunnels = px.tunnels.lock().unwrap().clone();
    assert_eq!(tunnels.len(), 2, "control + data connection: {tunnels:?}");
    assert_eq!(tunnels[0], format!("ftp.test:{}", ftp.port));
    assert!(tunnels[1].starts_with("ftp.test:") && tunnels[1] != tunnels[0], "{tunnels:?}");
}

#[test]
fn socks5_proxy_carries_both_control_and_data_connections() {
    through_proxy(ProxyKind::Socks5, spawn_socks5, None);
}

#[test]
fn socks5_proxy_with_credentials() {
    through_proxy(ProxyKind::Socks5, spawn_socks5, Some(("puser", "ppass")));
}

#[test]
fn http_connect_proxy_carries_both_control_and_data_connections() {
    through_proxy(ProxyKind::Http, spawn_http_connect, None);
}

#[test]
fn http_connect_proxy_with_credentials() {
    through_proxy(ProxyKind::Http, spawn_http_connect, Some(("puser", "ppass")));
}

#[test]
fn wrong_socks5_credentials_are_reported() {
    let ftp = spawn_ftp();
    let px = spawn_socks5(Some(("puser", "ppass")));
    let err = connect(&options("ftp.test", ftp.port, Some(proxy(ProxyKind::Socks5, px.port, Some(("puser", "nope"))))))
        .err()
        .unwrap();
    assert!(err.contains("rejected the username/password"), "{err}");
}

#[test]
fn http_proxy_demanding_credentials_we_did_not_send() {
    let ftp = spawn_ftp();
    let px = spawn_http_connect(Some(("puser", "ppass")));
    let err = connect(&options("ftp.test", ftp.port, Some(proxy(ProxyKind::Http, px.port, None))))
        .err()
        .unwrap();
    assert!(err.contains("Proxy CONNECT failed: HTTP/1.1 407"), "{err}");
}

#[test]
fn an_unreachable_proxy_is_named_in_the_error() {
    let err = connect(&options("ftp.test", 21, Some(proxy(ProxyKind::Socks5, 1, None)))).err().unwrap();
    assert!(err.contains("Cannot reach proxy 127.0.0.1:1"), "{err}");
}
