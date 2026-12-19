//! Runs the real `ftp-upload` binary against the fake servers.

mod common;

use common::*;
use std::process::{Command, Output};

struct Run {
    dir: TempDir,
}

impl Run {
    fn new() -> Self {
        Run { dir: TempDir::new() }
    }

    /// Write a `.env` pointing at the fake server; `extra` is more `KEY=VALUE` lines.
    fn config(&self, ftp: &FakeFtp, host: &str, extra: &str) {
        let env = format!(
            "FTPU_HOST={host}\nFTPU_PORT={}\nFTPU_USER={USER}\nFTPU_PASSWORD={PASS}\nFTPU_REMOTE_DIR=/images\nFTPU_BASE_URL=https://cdn.example.com/images\n{extra}",
            ftp.port
        );
        self.dir.file(".env", env.as_bytes());
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_env(args, &[])
    }

    /// Run with extra environment variables. Any `FTPU_*` already set in the
    /// developer's own environment is removed first so tests stay hermetic.
    fn run_env(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ftp-upload"));
        for (k, _) in std::env::vars() {
            if k.to_ascii_uppercase().starts_with("FTPU_") {
                cmd.env_remove(k);
            }
        }
        cmd.args(args).current_dir(self.dir.path()).envs(vars.iter().copied()).output().unwrap()
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).replace("\r\n", "\n")
}

#[test]
fn one_file_prints_the_remote_path_and_the_public_url() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "");
    r.dir.file("a.txt", b"hello");
    let o = r.run(&["a.txt"]);
    assert_eq!(out(&o), "Uploaded -> /images/a.txt\nURL: https://cdn.example.com/images/a.txt\n");
    assert_eq!(err(&o), "");
    assert!(o.status.success());
    assert_eq!(ftp.files.lock().unwrap().get("/images/a.txt").unwrap(), b"hello");
}

#[test]
fn a_batch_with_a_glob_and_a_missing_file_reports_each_and_exits_non_zero() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "");
    r.dir.file("a.txt", b"1");
    r.dir.file("b.txt", b"2");
    let o = r.run(&["*.txt", "missing.png"]);
    let stdout = out(&o);
    assert!(stdout.contains("Uploaded -> /images/a.txt\n"), "{stdout}");
    assert!(stdout.contains("Uploaded -> /images/b.txt\n"), "{stdout}");
    assert!(stdout.ends_with("2 uploaded, 1 failed\n"), "{stdout}");
    assert!(err(&o).contains("Failed  -> missing.png: File not found: missing.png"), "{}", err(&o));
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn remote_dir_inside_the_configured_one_extends_the_url() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "");
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt", "--remote-dir", "/images/2026"]);
    assert_eq!(out(&o), "Uploaded -> /images/2026/a.txt\nURL: https://cdn.example.com/images/2026/a.txt\n");
}

#[test]
fn remote_dir_outside_the_configured_one_prints_no_wrong_url() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "");
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt", "--remote-dir=/uploads"]);
    assert_eq!(out(&o), "Uploaded -> /uploads/a.txt\n");
    assert!(err(&o).contains("outside the configured remoteDir"), "{}", err(&o));
    assert!(o.status.success());
}

#[test]
fn two_arguments_with_the_same_base_name_do_not_overwrite_each_other() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "");
    std::fs::create_dir(r.dir.path().join("sub")).unwrap();
    r.dir.file("logo.png", b"first");
    r.dir.file("sub/logo.png", b"second");
    let o = r.run(&["logo.png", "sub/logo.png"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("Duplicate file name in this batch: logo.png"), "{}", err(&o));
    assert_eq!(ftp.files.lock().unwrap().get("/images/logo.png").unwrap(), b"first");
}

#[test]
fn no_match_is_an_error() {
    let r = Run::new();
    let o = r.run(&["*.zzz"]);
    assert_eq!(err(&o), "Error: No files matched: *.zzz\n");
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn with_no_settings_at_all_it_says_what_to_set() {
    let r = Run::new();
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt"]);
    let e = err(&o);
    assert_eq!(e, "Error: Missing required setting: FTPU_HOST (set it in the environment or in the env file)\n");
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn a_failed_login_names_the_problem_and_never_prints_the_password() {
    let ftp = spawn_ftp();
    let r = Run::new();
    let dotenv = format!("FTPU_HOST=127.0.0.1\nFTPU_PORT={}\nFTPU_USER={USER}\nFTPU_PASSWORD=wrong-pw-123\n", ftp.port);
    r.dir.file(".env", dotenv.as_bytes());
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt"]);
    assert_eq!(err(&o), "Error: Login failed: 530 Login incorrect.\n");
    assert!(!out(&o).contains("wrong-pw-123") && !err(&o).contains("wrong-pw-123"));
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn help_and_no_arguments() {
    let r = Run::new();
    let help = r.run(&["--help"]);
    assert!(help.status.success() && out(&help).starts_with("Usage: ftp-upload <file...>"));
    let none = r.run(&[]);
    assert_eq!(none.status.code(), Some(1));
    assert!(err(&none).starts_with("Usage: ftp-upload"));
}

#[test]
fn the_proxy_flag_overrides_ftpu_proxy_off() {
    let ftp = spawn_ftp();
    let px = spawn_socks5(None);
    let r = Run::new();
    r.config(&ftp, "ftp.test", "FTPU_PROXY=off\n");
    r.dir.file("a.txt", b"via socks");
    let url = format!("socks5://127.0.0.1:{}", px.port);
    let o = r.run(&["a.txt", "--proxy", &url]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(px.tunnels.lock().unwrap().len(), 2);
}

#[test]
fn a_proxy_in_dotenv_is_used_and_off_in_the_real_environment_beats_it() {
    let ftp = spawn_ftp();
    let px = spawn_http_connect(Some(("pu", "pp")));
    let r = Run::new();
    r.dir.file("a.txt", b"via http");
    r.config(&ftp, "ftp.test", &format!("FTPU_PROXY=http://pu:pp@127.0.0.1:{}\n", px.port));
    assert!(r.run(&["a.txt"]).status.success());
    assert_eq!(px.tunnels.lock().unwrap().len(), 2);

    // FTPU_PROXY=off from the real environment: `ftp.test` cannot be reached directly.
    let o = r.run_env(&["a.txt"], &[("FTPU_PROXY", "off")]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).starts_with("Error: Cannot connect to ftp.test"), "{}", err(&o));
}

#[test]
fn ftps_is_refused_with_a_clear_message() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "FTPU_SECURE=true\n");
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt"]);
    assert!(err(&o).contains("FTPS (secure: true) is not supported"), "{}", err(&o));
    assert_eq!(o.status.code(), Some(1));
}

fn env_for(ftp: &FakeFtp) -> Vec<(String, String)> {
    vec![
        ("FTPU_HOST".into(), "127.0.0.1".into()),
        ("FTPU_PORT".into(), ftp.port.to_string()),
        ("FTPU_USER".into(), USER.into()),
        ("FTPU_PASSWORD".into(), PASS.into()),
    ]
}

fn borrowed(v: &[(String, String)]) -> Vec<(&str, &str)> {
    v.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[test]
fn the_environment_alone_replaces_the_config_file() {
    let ftp = spawn_ftp();
    let r = Run::new(); // note: no .env at all
    r.dir.file("a.txt", b"from env");
    let mut vars = env_for(&ftp);
    vars.push(("FTPU_REMOTE_DIR".into(), "/envdir".into()));
    vars.push(("FTPU_BASE_URL".into(), "https://cdn.example.com/envdir".into()));
    let o = r.run_env(&["a.txt"], &borrowed(&vars));
    assert_eq!(out(&o), "Uploaded -> /envdir/a.txt\nURL: https://cdn.example.com/envdir/a.txt\n");
    assert_eq!(err(&o), "");
    assert_eq!(ftp.files.lock().unwrap().get("/envdir/a.txt").unwrap(), b"from env");
}

#[test]
fn environment_overrides_dotenv_and_a_flag_overrides_the_environment() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", ""); // .env says remoteDir=/images
    r.dir.file("a.txt", b"x");
    let vars = [("FTPU_REMOTE_DIR", "/from-env")];
    let o = r.run_env(&["a.txt"], &vars);
    assert!(out(&o).starts_with("Uploaded -> /from-env/a.txt\n"), "{}", out(&o));
    let o = r.run_env(&["a.txt", "--remote-dir", "/from-flag"], &vars);
    assert!(out(&o).starts_with("Uploaded -> /from-flag/a.txt\n"), "{}", out(&o));
}

#[test]
fn a_dotenv_file_in_the_working_directory_is_read() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.dir.file("a.txt", b"x");
    let dotenv = format!(
        "# local settings\nFTPU_HOST=127.0.0.1\nFTPU_PORT={}\nFTPU_USER={USER}\nFTPU_PASSWORD=\"{PASS}\"\nFTPU_REMOTE_DIR=/dot\n",
        ftp.port
    );
    r.dir.file(".env", dotenv.as_bytes());
    let o = r.run(&["a.txt"]);
    assert_eq!(out(&o), "Uploaded -> /dot/a.txt\n");
    // A real environment variable beats the .env file.
    let o = r.run_env(&["a.txt"], &[("FTPU_REMOTE_DIR", "/real-env")]);
    assert_eq!(out(&o), "Uploaded -> /real-env/a.txt\n");
}

#[test]
fn ftpu_proxy_routes_through_the_proxy_and_off_disables_the_file_proxy() {
    let ftp = spawn_ftp();
    let px = spawn_socks5(None);
    let r = Run::new();
    r.dir.file("a.txt", b"x");
    let mut vars = env_for(&ftp);
    vars[0].1 = "ftp.test".into();
    vars.push(("FTPU_PROXY".into(), format!("socks5://127.0.0.1:{}", px.port)));
    let o = r.run_env(&["a.txt"], &borrowed(&vars));
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(px.tunnels.lock().unwrap().len(), 2);

    // "off" beats a proxy that .env enables: ftp.test is then unreachable.
    r.config(&ftp, "ftp.test", &format!("FTPU_PROXY=socks5://127.0.0.1:{}\n", px.port));
    let o = r.run_env(&["a.txt"], &[("FTPU_PROXY", "off")]);
    assert!(err(&o).starts_with("Error: Cannot connect to ftp.test"), "{}", err(&o));
}

#[test]
fn a_bad_environment_value_names_the_variable() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.dir.file("a.txt", b"x");
    let mut vars = env_for(&ftp);
    vars.push(("FTPU_PORT".into(), "abc".into()));
    let o = r.run_env(&["a.txt"], &borrowed(&vars));
    assert_eq!(err(&o), "Error: FTPU_PORT must be an integer between 1 and 65535\n");
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn a_wrong_password_from_the_environment_is_never_printed() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.dir.file("a.txt", b"x");
    let mut vars = env_for(&ftp);
    vars[3].1 = "env-secret-987".into();
    let o = r.run_env(&["a.txt"], &borrowed(&vars));
    assert_eq!(err(&o), "Error: Login failed: 530 Login incorrect.\n");
    assert!(!out(&o).contains("env-secret-987") && !err(&o).contains("env-secret-987"));
}

#[test]
fn a_malformed_dotenv_line_is_reported_by_number_only() {
    let r = Run::new();
    r.dir.file("a.txt", b"x");
    r.dir.file(".env", b"FTPU_HOST=h\nFTPU_PASSWORD hunter2\n");
    let o = r.run(&["a.txt"]);
    assert_eq!(err(&o), "Error: Invalid line 2 in .env (expected KEY=VALUE)\n");
}

#[test]
fn a_file_name_with_spaces_uploads_and_gets_an_encoded_url() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.config(&ftp, "127.0.0.1", "");
    r.dir.file("My Shot #1.png", b"pixels");
    let o = r.run(&["My Shot #1.png"]);
    assert_eq!(
        out(&o),
        "Uploaded -> /images/My Shot #1.png\nURL: https://cdn.example.com/images/My%20Shot%20%231.png\n"
    );
    assert_eq!(ftp.files.lock().unwrap().get("/images/My Shot #1.png").unwrap(), b"pixels");
}

fn dotenv_text(ftp: &FakeFtp, remote_dir: &str) -> String {
    format!(
        "FTPU_HOST=127.0.0.1\nFTPU_PORT={}\nFTPU_USER={USER}\nFTPU_PASSWORD={PASS}\nFTPU_REMOTE_DIR={remote_dir}\n",
        ftp.port
    )
}

#[test]
fn env_file_reads_settings_from_a_file_in_another_directory() {
    let ftp = spawn_ftp();
    let r = Run::new(); // working directory: holds the upload, no .env
    let settings_dir = TempDir::new(); // somewhere else entirely
    let file = settings_dir.file("prod.env", dotenv_text(&ftp, "/from-file").as_bytes());
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt", "--env-file", &file]);
    assert_eq!(out(&o), "Uploaded -> /from-file/a.txt\n");
    assert_eq!(err(&o), "");
}

#[test]
fn env_file_replaces_the_dot_env_in_the_working_directory() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.dir.file(".env", dotenv_text(&ftp, "/from-dot-env").as_bytes());
    r.dir.file("other.env", dotenv_text(&ftp, "/from-other").as_bytes());
    r.dir.file("a.txt", b"x");
    assert_eq!(out(&r.run(&["a.txt"])), "Uploaded -> /from-dot-env/a.txt\n");
    assert_eq!(out(&r.run(&["a.txt", "--env-file", "other.env"])), "Uploaded -> /from-other/a.txt\n");
    // Not merged: a setting that only .env has must not leak in.
    r.dir.file("partial.env", format!("FTPU_HOST=127.0.0.1\nFTPU_PORT={}\n", ftp.port).as_bytes());
    let o = r.run(&["a.txt", "--env-file", "partial.env"]);
    assert_eq!(err(&o), "Error: Missing required setting: FTPU_USER (set it in the environment or in the env file)\n");
}

#[test]
fn real_environment_still_beats_the_env_file_and_a_flag_beats_both() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.dir.file("prod.env", dotenv_text(&ftp, "/from-file").as_bytes());
    r.dir.file("a.txt", b"x");
    let o = r.run_env(&["a.txt", "--env-file", "prod.env"], &[("FTPU_REMOTE_DIR", "/from-env")]);
    assert_eq!(out(&o), "Uploaded -> /from-env/a.txt\n");
    let o = r.run_env(&["a.txt", "--env-file", "prod.env", "--remote-dir", "/from-flag"], &[("FTPU_REMOTE_DIR", "/from-env")]);
    assert_eq!(out(&o), "Uploaded -> /from-flag/a.txt\n");
}

#[test]
fn a_missing_env_file_is_an_error_even_when_a_dot_env_exists() {
    let ftp = spawn_ftp();
    let r = Run::new();
    r.dir.file(".env", dotenv_text(&ftp, "/x").as_bytes());
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt", "--env-file", "nope.env"]);
    assert_eq!(err(&o), "Error: Env file not found: nope.env\n");
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn a_bad_line_in_the_env_file_names_that_file_and_the_line_only() {
    let r = Run::new();
    r.dir.file("prod.env", b"FTPU_HOST=h\nFTPU_PASSWORD hunter2\n");
    r.dir.file("a.txt", b"x");
    let o = r.run(&["a.txt", "--env-file", "prod.env"]);
    assert_eq!(err(&o), "Error: Invalid line 2 in prod.env (expected KEY=VALUE)\n");
}
