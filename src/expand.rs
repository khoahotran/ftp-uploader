//! Expand command-line arguments: literal paths pass through, glob patterns
//! (`*`, `?`, `[ ]`) are matched against the file system.
//!
//! Globbing is done here so that it also works in PowerShell, which does not
//! expand `*` itself.

use glob::{glob_with, MatchOptions, Pattern};
use std::collections::HashSet;
use std::path::Path;

pub fn is_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

/// Literal arguments are returned verbatim (even if the file does not exist: the
/// uploader reports that per file). Globs match files only; dot-files need an
/// explicit leading dot. Duplicates are dropped, first occurrence wins, and
/// argument order is kept. Matches of one pattern come out sorted by name.
pub fn expand_paths(patterns: &[String], cwd: &Path) -> Result<Vec<String>, String> {
    let options = MatchOptions {
        case_sensitive: !cfg!(windows),
        require_literal_separator: true,
        require_literal_leading_dot: true,
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut add = |p: String| {
        if seen.insert(p.clone()) {
            out.push(p);
        }
    };

    for pattern in patterns {
        if !is_glob(pattern) {
            add(pattern.clone());
            continue;
        }
        // Absolute patterns are used as written; relative ones are anchored at `cwd`
        // (escaped, so a `[` in the directory name is not read as a glob).
        let absolute = Path::new(pattern).is_absolute();
        let full = if absolute {
            pattern.clone()
        } else {
            format!("{}/{pattern}", Pattern::escape(&cwd.to_string_lossy()))
        };
        let paths = glob_with(&full, options)
            .map_err(|e| format!("Invalid glob pattern {pattern}: {e}"))?;
        for entry in paths.flatten() {
            if !entry.is_file() {
                continue;
            }
            let shown = if absolute {
                entry.as_path()
            } else {
                entry.strip_prefix(cwd).unwrap_or(&entry)
            };
            add(shown.to_string_lossy().into_owned());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn detects_glob_metacharacters() {
        assert!(is_glob("*.png") && is_glob("a?.png") && is_glob("img[0-9].png"));
        assert!(!is_glob("photo.png") && !is_glob("./dir/photo.png"));
    }

    #[test]
    fn a_glob_matches_files_only() {
        let t = TempDir::new();
        t.file("a.png", "");
        t.file("b.png", "");
        t.file("c.jpg", "");
        std::fs::create_dir(t.path().join("dir.png")).unwrap();
        let got = expand_paths(&args(&["*.png"]), t.path()).unwrap();
        assert_eq!(got, ["a.png", "b.png"]);
    }

    #[test]
    fn a_glob_that_matches_nothing_gives_nothing() {
        let t = TempDir::new();
        assert!(expand_paths(&args(&["*.png"]), t.path()).unwrap().is_empty());
    }

    #[test]
    fn literal_paths_pass_through_even_when_missing() {
        let t = TempDir::new();
        let got = expand_paths(&args(&["./nope.png", "x/y.png"]), t.path()).unwrap();
        assert_eq!(got, ["./nope.png", "x/y.png"]);
    }

    #[test]
    fn a_literal_and_a_glob_naming_the_same_file_are_deduplicated() {
        let t = TempDir::new();
        t.file("a.png", "");
        t.file("b.png", "");
        let got = expand_paths(&args(&["a.png", "*.png"]), t.path()).unwrap();
        assert_eq!(got, ["a.png", "b.png"]);
    }

    #[test]
    fn literal_arguments_keep_their_command_line_order() {
        let t = TempDir::new();
        let got = expand_paths(&args(&["z.png", "a.png", "m.png"]), t.path()).unwrap();
        assert_eq!(got, ["z.png", "a.png", "m.png"]);
    }

    #[test]
    fn a_glob_keeps_its_position_among_literals() {
        let t = TempDir::new();
        t.file("a.jpg", "");
        t.file("b.jpg", "");
        let got = expand_paths(&args(&["z.png", "*.jpg", "m.png"]), t.path()).unwrap();
        assert_eq!(got, ["z.png", "a.jpg", "b.jpg", "m.png"]);
    }

    #[test]
    fn globs_descend_into_sub_directories_when_asked() {
        let t = TempDir::new();
        t.file("shots/a.jpg", "");
        t.file("shots/deep/b.jpg", "");
        let got = expand_paths(&args(&["shots/*.jpg"]), t.path()).unwrap();
        assert_eq!(got.len(), 1);
        assert!(got[0].ends_with("a.jpg") && got[0].starts_with("shots"));
    }

    #[test]
    fn star_does_not_match_dot_files() {
        let t = TempDir::new();
        t.file(".hidden.png", "");
        t.file("shown.png", "");
        assert_eq!(expand_paths(&args(&["*.png"]), t.path()).unwrap(), ["shown.png"]);
    }

    #[test]
    fn a_bracket_in_the_working_directory_is_not_a_pattern() {
        let t = TempDir::new();
        t.file("odd[1]/a.png", "");
        let cwd = t.path().join("odd[1]");
        assert_eq!(expand_paths(&args(&["*.png"]), &cwd).unwrap(), ["a.png"]);
    }

    #[test]
    fn an_invalid_pattern_is_an_error() {
        let t = TempDir::new();
        assert!(expand_paths(&args(&["a[.png"]), t.path()).is_err());
    }
}
