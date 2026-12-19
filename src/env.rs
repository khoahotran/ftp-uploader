//! Settings from the environment: `FTPU_*` process variables and an env file, which
//! is `.env` in the working directory (optional) or the file named by `--env-file`
//! (which must exist).
//!
//! Precedence (highest first): command-line flags, real environment variables, then
//! the env file. Only `FTPU_*` names are read, so an unrelated variable (or a
//! system-wide `FTP_PROXY`) is never picked up.

use std::collections::HashMap;
use std::path::Path;

pub const PREFIX: &str = "FTPU_";

#[derive(Debug, Default, Clone)]
pub struct Env {
    vars: HashMap<String, String>,
}

impl Env {
    pub fn new() -> Self {
        Env::default()
    }

    /// Process environment plus an env file: `env_file` when given (it must exist),
    /// otherwise `<dir>/.env` when that exists.
    pub fn load(dir: &Path, env_file: Option<&Path>) -> Result<Env, String> {
        let process = std::env::vars_os().filter_map(|(k, v)| Some((k.to_str()?.to_string(), v.to_str()?.to_string())));
        let (path, explicit) = match env_file {
            Some(p) => (p.to_path_buf(), true),
            None => (dir.join(".env"), false),
        };
        let origin = if explicit { path.display().to_string() } else { ".env".to_string() };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("Env file not found: {}", path.display()))
            }
            Err(e) => return Err(format!("Cannot read {origin}: {e}")),
        };
        Env::from_sources(process, text.as_deref().map(|t| (origin.as_str(), t)))
    }

    /// Merge the two sources; `process` wins over `dotenv`.
    pub fn from_sources(
        process: impl IntoIterator<Item = (String, String)>,
        dotenv: Option<(&str, &str)>,
    ) -> Result<Env, String> {
        let mut env = Env::new();
        for (k, v) in process {
            let key = k.to_ascii_uppercase();
            if key.starts_with(PREFIX) && !v.is_empty() {
                env.vars.insert(key, v);
            }
        }
        if let Some((origin, text)) = dotenv {
            for (k, v) in parse_dotenv(text, origin)? {
                env.vars.entry(k).or_insert(v);
            }
        }
        Ok(env)
    }

    /// The value, or `None` when unset or empty.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str).filter(|v| !v.is_empty())
    }

    #[cfg(test)]
    pub fn with(pairs: &[(&str, &str)]) -> Env {
        Env::from_sources(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())), None).unwrap()
    }
}

/// Parse `KEY=VALUE` lines. Blank lines and `#` comments are skipped, `export `
/// is allowed, values may be wrapped in single or double quotes, and an unquoted
/// value ends at ` #`. Keys outside the `FTPU_` namespace are ignored. A bad line
/// is reported by number (and `origin`, the file name) only: its text may be a secret.
pub fn parse_dotenv(text: &str, origin: &str) -> Result<Vec<(String, String)>, String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim_start).unwrap_or(line);
        let bad = || format!("Invalid line {} in {origin} (expected KEY=VALUE)", i + 1);
        let (key, value) = line.split_once('=').ok_or_else(bad)?;
        let key = key.trim();
        let valid_key = !key.is_empty()
            && !key.starts_with(|c: char| c.is_ascii_digit())
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid_key {
            return Err(bad());
        }
        if !key.to_ascii_uppercase().starts_with(PREFIX) {
            continue;
        }
        out.push((key.to_ascii_uppercase(), unquote(value.trim())));
    }
    Ok(out)
}

fn unquote(value: &str) -> String {
    for quote in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            if value.len() >= 2 {
                return inner.to_string();
            }
        }
    }
    match value.find(" #") {
        Some(i) => value[..i].trim_end().to_string(),
        None => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn parses_plain_pairs_comments_and_export() {
        let got = parse_dotenv("# comment\n\nFTPU_HOST=ftp.example.com\nexport FTPU_USER = bob\n", ".env").unwrap();
        assert_eq!(got, kv(&[("FTPU_HOST", "ftp.example.com"), ("FTPU_USER", "bob")]));
    }

    #[test]
    fn quoted_values_keep_hashes_and_spaces() {
        let got = parse_dotenv("FTPU_PASSWORD=\"p #ss word\"\nFTPU_USER='a b'\n", ".env").unwrap();
        assert_eq!(got, kv(&[("FTPU_PASSWORD", "p #ss word"), ("FTPU_USER", "a b")]));
    }

    #[test]
    fn an_unquoted_value_ends_at_a_space_hash() {
        let got = parse_dotenv("FTPU_HOST=h # trailing note\nFTPU_PASSWORD=pa#ss\n", ".env").unwrap();
        assert_eq!(got, kv(&[("FTPU_HOST", "h"), ("FTPU_PASSWORD", "pa#ss")]));
    }

    #[test]
    fn a_value_may_contain_equals_signs() {
        let got = parse_dotenv("FTPU_PASSWORD=a=b==\n", ".env").unwrap();
        assert_eq!(got, kv(&[("FTPU_PASSWORD", "a=b==")]));
    }

    #[test]
    fn crlf_and_a_bom_are_tolerated() {
        let got = parse_dotenv("\u{feff}FTPU_HOST=h\r\nFTPU_USER=u\r\n", ".env").unwrap();
        assert_eq!(got, kv(&[("FTPU_HOST", "h"), ("FTPU_USER", "u")]));
    }

    #[test]
    fn other_namespaces_are_ignored() {
        let got = parse_dotenv("PATH=/bin\nFTP_PROXY=http://x:1\nFTPU_HOST=h\n", ".env").unwrap();
        assert_eq!(got, kv(&[("FTPU_HOST", "h")]));
    }

    #[test]
    fn a_bad_line_is_reported_by_number_without_echoing_it() {
        let e = parse_dotenv("FTPU_HOST=h\nFTPU_PASSWORD hunter2\n", ".env").unwrap_err();
        assert_eq!(e, "Invalid line 2 in .env (expected KEY=VALUE)");
        assert!(!e.contains("hunter2"));
        assert!(parse_dotenv("1BAD=x\n", ".env").is_err());
        assert!(parse_dotenv("=x\n", ".env").is_err());
    }

    #[test]
    fn real_environment_beats_the_dotenv_file() {
        let env = Env::from_sources(
            kv(&[("FTPU_HOST", "from-process"), ("PATH", "/bin")]),
            Some((".env", "FTPU_HOST=from-file\nFTPU_USER=from-file\n")),
        )
        .unwrap();
        assert_eq!(env.get("FTPU_HOST"), Some("from-process"));
        assert_eq!(env.get("FTPU_USER"), Some("from-file"));
        assert_eq!(env.get("PATH"), None);
    }

    #[test]
    fn an_empty_process_variable_does_not_shadow_the_file() {
        let env = Env::from_sources(kv(&[("FTPU_HOST", "")]), Some((".env", "FTPU_HOST=from-file\n"))).unwrap();
        assert_eq!(env.get("FTPU_HOST"), Some("from-file"));
    }

    #[test]
    fn names_are_case_insensitive_like_windows() {
        let env = Env::from_sources(kv(&[("ftpu_host", "h")]), None).unwrap();
        assert_eq!(env.get("FTPU_HOST"), Some("h"));
    }

    #[test]
    fn an_error_names_the_file_it_came_from() {
        let e = parse_dotenv("bad line\n", "C:/secrets/prod.env").unwrap_err();
        assert_eq!(e, "Invalid line 1 in C:/secrets/prod.env (expected KEY=VALUE)");
    }

    #[test]
    fn load_reads_an_explicit_env_file_from_anywhere() {
        let t = crate::testutil::TempDir::new();
        let file = t.file("prod.env", "FTPU_ENVFILE_TEST_VALUE=from-explicit-file\n");
        let elsewhere = crate::testutil::TempDir::new();
        let env = Env::load(elsewhere.path(), Some(&file)).unwrap();
        assert_eq!(env.get("FTPU_ENVFILE_TEST_VALUE"), Some("from-explicit-file"));
    }

    #[test]
    fn an_explicit_env_file_replaces_the_default_dot_env() {
        let t = crate::testutil::TempDir::new();
        t.file(".env", "FTPU_ENVFILE_TEST_VALUE=from-default\n");
        let other = t.file("other.env", "FTPU_ENVFILE_TEST_OTHER=from-other\n");
        let env = Env::load(t.path(), Some(&other)).unwrap();
        assert_eq!(env.get("FTPU_ENVFILE_TEST_VALUE"), None, "the default .env must not be read");
        assert_eq!(env.get("FTPU_ENVFILE_TEST_OTHER"), Some("from-other"));
    }

    #[test]
    fn a_missing_explicit_env_file_is_an_error_but_a_missing_default_is_not() {
        let t = crate::testutil::TempDir::new();
        assert!(Env::load(t.path(), None).is_ok());
        let e = Env::load(t.path(), Some(&t.path().join("nope.env"))).unwrap_err();
        assert!(e.starts_with("Env file not found: "), "{e}");
    }
}
