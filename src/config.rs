//! Settings, read from `FTPU_*` environment variables (real ones, or a `.env`
//! file in the working directory; see [`crate::env`]).

use crate::env::Env;
use crate::proxy::{parse_proxy_url, ProxyOptions};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub host: String,
    pub user: String,
    pub password: String,
    pub port: u16,
    pub secure: bool,
    pub remote_dir: String,
    pub base_url: Option<String>,
    /// `None` when `FTPU_PROXY` is unset or `off`.
    pub proxy: Option<ProxyOptions>,
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Build the settings. Error messages name the variable and never repeat its
/// value (it may be the password, or a proxy URL with credentials).
pub fn load_config(env: &Env) -> Result<Config, String> {
    let required = |var: &str| -> Result<String, String> {
        env.get(var)
            .map(String::from)
            .ok_or_else(|| format!("Missing required setting: {var} (set it in the environment or in the env file)"))
    };
    let host = required("FTPU_HOST")?;
    let user = required("FTPU_USER")?;
    let password = required("FTPU_PASSWORD")?;

    let port = match env.get("FTPU_PORT") {
        None => 21,
        Some(v) => v
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or("FTPU_PORT must be an integer between 1 and 65535")?,
    };
    let secure = match env.get("FTPU_SECURE") {
        None => false,
        Some(v) => parse_bool(v).ok_or("FTPU_SECURE must be true or false")?,
    };
    let proxy = match env.get("FTPU_PROXY") {
        None => None,
        Some(v) if parse_bool(v) == Some(false) => None,
        Some(v) => Some(parse_proxy_url(v).map_err(|_| {
            "FTPU_PROXY must be [socks5|http]://[user:pass@]host:port, or \"off\"".to_string()
        })?),
    };

    Ok(Config {
        host,
        user,
        password,
        port,
        secure,
        remote_dir: env.get("FTPU_REMOTE_DIR").unwrap_or("/").to_string(),
        base_url: env.get("FTPU_BASE_URL").map(String::from),
        proxy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::ProxyKind;

    const MIN: [(&str, &str); 3] = [("FTPU_HOST", "h"), ("FTPU_USER", "u"), ("FTPU_PASSWORD", "p")];

    fn load(extra: &[(&str, &str)]) -> Result<Config, String> {
        let mut pairs = MIN.to_vec();
        pairs.extend_from_slice(extra);
        load_config(&Env::with(&pairs))
    }

    #[test]
    fn host_user_and_password_are_enough_and_the_rest_defaults() {
        let c = load(&[]).unwrap();
        assert_eq!((c.host.as_str(), c.user.as_str(), c.password.as_str()), ("h", "u", "p"));
        assert_eq!((c.port, c.secure, c.remote_dir.as_str(), c.base_url, c.proxy), (21, false, "/", None, None));
    }

    #[test]
    fn every_setting_is_read() {
        let c = load(&[
            ("FTPU_PORT", "2121"),
            ("FTPU_SECURE", "false"),
            ("FTPU_REMOTE_DIR", "/images"),
            ("FTPU_BASE_URL", "https://cdn.example.com/images"),
        ])
        .unwrap();
        assert_eq!((c.port, c.remote_dir.as_str()), (2121, "/images"));
        assert_eq!(c.base_url.as_deref(), Some("https://cdn.example.com/images"));
    }

    #[test]
    fn each_required_setting_is_enforced_by_name() {
        for missing in ["FTPU_HOST", "FTPU_USER", "FTPU_PASSWORD"] {
            let pairs: Vec<_> = MIN.iter().copied().filter(|(k, _)| *k != missing).collect();
            let e = load_config(&Env::with(&pairs)).unwrap_err();
            assert_eq!(e, format!("Missing required setting: {missing} (set it in the environment or in the env file)"));
        }
    }

    #[test]
    fn nothing_at_all_asks_for_the_host() {
        let e = load_config(&Env::new()).unwrap_err();
        assert!(e.starts_with("Missing required setting: FTPU_HOST"), "{e}");
    }

    #[test]
    fn an_empty_value_counts_as_unset() {
        let e = load(&[("FTPU_HOST", "")]).unwrap();
        assert_eq!(e.host, "h"); // the empty override is ignored, the earlier value stays
        let e = load_config(&Env::with(&[("FTPU_HOST", ""), ("FTPU_USER", "u"), ("FTPU_PASSWORD", "p")])).unwrap_err();
        assert!(e.contains("FTPU_HOST"), "{e}");
    }

    #[test]
    fn secure_accepts_common_boolean_spellings() {
        for (v, want) in [("true", true), ("1", true), ("YES", true), ("on", true), ("false", false), ("0", false), ("off", false)] {
            assert_eq!(load(&[("FTPU_SECURE", v)]).unwrap().secure, want, "{v}");
        }
    }

    #[test]
    fn bad_numbers_and_booleans_name_the_variable() {
        for (var, value, msg) in [
            ("FTPU_PORT", "abc", "FTPU_PORT must be an integer between 1 and 65535"),
            ("FTPU_PORT", "0", "FTPU_PORT must be an integer between 1 and 65535"),
            ("FTPU_PORT", "70000", "FTPU_PORT must be an integer between 1 and 65535"),
            ("FTPU_PORT", "21.5", "FTPU_PORT must be an integer between 1 and 65535"),
            ("FTPU_SECURE", "maybe", "FTPU_SECURE must be true or false"),
        ] {
            assert_eq!(load(&[(var, value)]).unwrap_err(), msg, "{var}={value}");
        }
    }

    #[test]
    fn a_proxy_url_turns_the_proxy_on() {
        let c = load(&[("FTPU_PROXY", "socks5://pu:pp@proxy.corp:1080")]).unwrap();
        let p = c.proxy.unwrap();
        assert_eq!((p.kind, p.host.as_str(), p.port), (ProxyKind::Socks5, "proxy.corp", 1080));
        assert_eq!((p.user.as_deref(), p.password.as_deref()), (Some("pu"), Some("pp")));
    }

    #[test]
    fn an_http_proxy_url() {
        let p = load(&[("FTPU_PROXY", "http://proxy.corp:8080")]).unwrap().proxy.unwrap();
        assert_eq!((p.kind, p.user), (ProxyKind::Http, None));
    }

    #[test]
    fn off_and_its_synonyms_mean_no_proxy() {
        for v in ["off", "OFF", "false", "0", "no"] {
            assert_eq!(load(&[("FTPU_PROXY", v)]).unwrap().proxy, None, "{v}");
        }
    }

    #[test]
    fn a_bad_proxy_never_echoes_its_credentials() {
        for bad in ["ftp://user:hunter2@h:1", "socks5://user:hunter2@h", "true"] {
            let e = load(&[("FTPU_PROXY", bad)]).unwrap_err();
            assert!(e.starts_with("FTPU_PROXY must be"), "{e}");
            assert!(!e.contains("hunter2"), "{e}");
        }
    }
}
