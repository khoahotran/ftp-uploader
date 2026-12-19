//! Public URL printed after an upload.

/// `baseUrl` + `/` + `rel` (a file name, optionally behind a sub-directory).
/// `rel` is percent-encoded segment by segment, so a name like `my shot #1.png`
/// gives a working link. `None` when no base URL is configured.
pub fn build_url(base_url: Option<&str>, rel: &str) -> Option<String> {
    let base = base_url.filter(|b| !b.is_empty())?;
    Some(format!("{}/{}", base.trim_end_matches('/'), encode_path(rel)))
}

/// Percent-encode everything except unreserved characters (RFC 3986) and `/`.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Where `used_dir` sits relative to `config_dir`, as a path prefix for the URL.
///
/// `baseUrl` is the public address of the config's `remoteDir`. When `--remote-dir`
/// points somewhere else, the URL is only known if that directory is inside
/// `remoteDir` (`""` for the same directory, `"2026/"` for a sub-directory).
/// Outside it, `None`: printing a guessed URL would be a wrong URL.
pub fn dir_prefix(config_dir: &str, used_dir: &str) -> Option<String> {
    let config = config_dir.trim_end_matches('/');
    let used = used_dir.trim_end_matches('/');
    if used == config {
        return Some(String::new());
    }
    used.strip_prefix(config)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(|rest| format!("{rest}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_base_url_means_no_url() {
        assert_eq!(build_url(None, "a.png"), None);
        assert_eq!(build_url(Some(""), "a.png"), None);
    }

    #[test]
    fn joins_with_exactly_one_slash() {
        for base in ["https://cdn.example.com/img", "https://cdn.example.com/img/", "https://cdn.example.com/img///"] {
            assert_eq!(build_url(Some(base), "a.png").unwrap(), "https://cdn.example.com/img/a.png");
        }
    }

    #[test]
    fn spaces_and_reserved_characters_are_percent_encoded() {
        let base = Some("http://cdn.example.com/img");
        assert_eq!(build_url(base, "Screenshot 2026-12-16 105445.png").unwrap(), "http://cdn.example.com/img/Screenshot%202026-12-16%20105445.png");
        assert_eq!(build_url(base, "a#b?c%d&e.png").unwrap(), "http://cdn.example.com/img/a%23b%3Fc%25d%26e.png");
    }

    #[test]
    fn non_ascii_names_are_encoded_as_utf8_bytes() {
        let url = build_url(Some("http://h"), "ảnh.png").unwrap();
        assert_eq!(url, "http://h/%E1%BA%A3nh.png");
    }

    #[test]
    fn slashes_and_unreserved_characters_are_kept() {
        assert_eq!(build_url(Some("http://h"), "2026/12/a-b_c.~x.png").unwrap(), "http://h/2026/12/a-b_c.~x.png");
    }

    #[test]
    fn same_directory_has_an_empty_prefix() {
        assert_eq!(dir_prefix("/images", "/images").as_deref(), Some(""));
        assert_eq!(dir_prefix("/images/", "/images").as_deref(), Some(""));
        assert_eq!(dir_prefix("/", "/").as_deref(), Some(""));
    }

    #[test]
    fn a_sub_directory_becomes_a_url_prefix() {
        assert_eq!(dir_prefix("/images", "/images/2026").as_deref(), Some("2026/"));
        assert_eq!(dir_prefix("/images", "/images/2026/12/").as_deref(), Some("2026/12/"));
        assert_eq!(dir_prefix("/", "/uploads").as_deref(), Some("uploads/"));
    }

    #[test]
    fn a_directory_outside_remote_dir_has_no_url() {
        assert_eq!(dir_prefix("/images", "/uploads"), None);
        assert_eq!(dir_prefix("/images", "/images2"), None);
        assert_eq!(dir_prefix("/images/a", "/images"), None);
    }
}
