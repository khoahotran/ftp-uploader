//! Command-line front end: argument parsing and the upload run.

use crate::config::load_config;
use crate::env::Env;
use crate::expand::expand_paths;
use crate::ftp::{connect, ConnectOptions};
use crate::proxy::parse_proxy_url;
use crate::uploader::{upload_files, UploadResult};
use crate::url::{build_url, dir_prefix};
use std::path::Path;

pub const USAGE: &str = "Usage: ftp-upload <file...> [options]

Uploads one or more files to a plain-FTP server.
Positional arguments may be literal paths or glob patterns (*, ?, [ ]).

Arguments:
  <file...>            One or more local file paths and/or glob patterns

Options:
  --env-file <path>    Read settings from this file instead of ./.env
  --remote-dir <dir>   Remote directory (overrides FTPU_REMOTE_DIR)
  --proxy <url>        SOCKS5 or HTTP proxy, e.g.
                       socks5://user:pass@host:1080 or http://user:pass@host:8080
                       (overrides FTPU_PROXY)
  --help, -h           Show this help

Settings come from FTPU_* environment variables, or from a .env file in the
working directory, or from the file named by --env-file (real variables win over
the file; flags win over both):
  FTPU_HOST, FTPU_USER, FTPU_PASSWORD      required
  FTPU_PORT (21), FTPU_SECURE (false), FTPU_REMOTE_DIR (/), FTPU_BASE_URL,
  FTPU_PROXY (socks5://... or http://..., or off)
";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub files: Vec<String>,
    pub env_file: Option<String>,
    pub remote_dir: Option<String>,
    pub proxy: Option<String>,
    pub help: bool,
}

/// Parse the arguments after the program name. Options accept `--name value` and
/// `--name=value`; everything after a bare `--` is a file argument.
pub fn parse_args(raw: &[String]) -> Result<Args, String> {
    let mut args = Args::default();
    let mut it = raw.iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            args.files.extend(it.by_ref().cloned());
            break;
        }
        if arg == "--help" || arg == "-h" {
            args.help = true;
            continue;
        }
        let Some(option) = arg.strip_prefix("--") else {
            args.files.push(arg.clone());
            continue;
        };
        let (name, inline) = match option.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (option, None),
        };
        let slot = match name {
            "env-file" => &mut args.env_file,
            "remote-dir" => &mut args.remote_dir,
            "proxy" => &mut args.proxy,
            _ => return Err(format!("Unknown option: --{name}")),
        };
        let value = match inline {
            Some(v) => v,
            None => it.next().cloned().ok_or_else(|| format!("Option --{name} requires a value"))?,
        };
        *slot = Some(value);
    }
    Ok(args)
}

/// Run the tool; returns the process exit code.
pub fn run(raw: &[String]) -> i32 {
    match run_inner(raw) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e}");
            1
        }
    }
}

fn run_inner(raw: &[String]) -> Result<i32, String> {
    let args = parse_args(raw)?;
    if args.help {
        println!("{USAGE}");
        return Ok(0);
    }
    if args.files.is_empty() {
        eprintln!("{USAGE}");
        return Ok(1);
    }

    let cwd = std::env::current_dir().map_err(|e| format!("Cannot read the working directory: {e}"))?;
    let files = expand_paths(&args.files, &cwd)?;
    if files.is_empty() {
        return Err(format!("No files matched: {}", args.files.join(", ")));
    }

    let env = Env::load(&cwd, args.env_file.as_deref().map(Path::new))?;
    let config = load_config(&env)?;
    let remote_dir = args.remote_dir.clone().unwrap_or_else(|| config.remote_dir.clone());
    let proxy = match &args.proxy {
        Some(url) => Some(parse_proxy_url(url)?),
        None => config.proxy.clone(),
    };

    let mut ftp = connect(&ConnectOptions {
        host: config.host.clone(),
        port: config.port,
        user: config.user.clone(),
        password: config.password.clone(),
        secure: config.secure,
        proxy,
    })?;
    let results = upload_files(&mut ftp, &files, &remote_dir);
    ftp.quit();
    let results = results?;

    let failed = report(&results, config.base_url.as_deref(), &config.remote_dir, &remote_dir, files.len());
    Ok(if failed > 0 { 1 } else { 0 })
}

/// Print one line per file plus a summary for batches; returns the failure count.
fn report(
    results: &[UploadResult],
    base_url: Option<&str>,
    config_dir: &str,
    used_dir: &str,
    input_count: usize,
) -> usize {
    let prefix = dir_prefix(config_dir, used_dir);
    let (mut ok, mut failed) = (0, 0);
    let mut warned = false;
    for r in results {
        match &r.outcome {
            Ok(remote) => {
                ok += 1;
                println!("Uploaded -> {remote}");
                let name = Path::new(&r.local_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match &prefix {
                    Some(p) => {
                        if let Some(url) = build_url(base_url, &format!("{p}{name}")) {
                            println!("URL: {url}");
                        }
                    }
                    None if base_url.is_some() && !warned => {
                        warned = true;
                        eprintln!(
                            "Note: {used_dir} is outside the configured remoteDir {config_dir}, so no public URL is printed"
                        );
                    }
                    None => {}
                }
            }
            Err(e) => {
                failed += 1;
                eprintln!("Failed  -> {}: {e}", r.local_path);
            }
        }
    }
    if input_count > 1 {
        println!("{ok} uploaded, {failed} failed");
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(list: &[&str]) -> Result<Args, String> {
        parse_args(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn collects_files_and_options() {
        let a = parse(&["a.png", "b.png", "--remote-dir", "/x", "--proxy", "h:1"]).unwrap();
        assert_eq!(a.files, ["a.png", "b.png"]);
        assert_eq!((a.remote_dir.as_deref(), a.proxy.as_deref()), (Some("/x"), Some("h:1")));
    }

    #[test]
    fn accepts_the_name_equals_value_form() {
        let a = parse(&["--remote-dir=/up/2026", "f"]).unwrap();
        assert_eq!(a.remote_dir.as_deref(), Some("/up/2026"));
    }

    #[test]
    fn a_value_may_contain_equals_signs() {
        assert_eq!(parse(&["--proxy=http://u:p=q@h:1"]).unwrap().proxy.as_deref(), Some("http://u:p=q@h:1"));
    }

    #[test]
    fn help_flags() {
        assert!(parse(&["--help"]).unwrap().help);
        assert!(parse(&["-h"]).unwrap().help);
    }

    #[test]
    fn a_missing_option_value_is_an_error() {
        assert_eq!(parse(&["f", "--proxy"]).unwrap_err(), "Option --proxy requires a value");
    }

    #[test]
    fn an_unknown_option_is_an_error() {
        assert_eq!(parse(&["--nope"]).unwrap_err(), "Unknown option: --nope");
    }

    #[test]
    fn env_file_takes_a_value_in_both_forms() {
        assert_eq!(parse(&["--env-file", "prod.env", "f"]).unwrap().env_file.as_deref(), Some("prod.env"));
        assert_eq!(parse(&["--env-file=C:\\x\\prod.env", "f"]).unwrap().env_file.as_deref(), Some("C:\\x\\prod.env"));
        assert_eq!(parse(&["f", "--env-file"]).unwrap_err(), "Option --env-file requires a value");
    }

    #[test]
    fn the_old_config_option_is_gone() {
        assert_eq!(parse(&["--config", "x.json"]).unwrap_err(), "Unknown option: --config");
    }

    #[test]
    fn double_dash_ends_option_parsing() {
        let a = parse(&["--", "--weird-name.png", "-"]).unwrap();
        assert_eq!(a.files, ["--weird-name.png", "-"]);
    }

    #[test]
    fn no_arguments_is_an_empty_run() {
        assert_eq!(parse(&[]).unwrap(), Args::default());
    }
}
