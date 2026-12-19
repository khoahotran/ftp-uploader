//! Upload a batch of files through any [`FtpClient`].

use std::collections::HashSet;
use std::path::Path;

/// The two operations the uploader needs; `ftp::Ftp` implements it, tests mock it.
pub trait FtpClient {
    /// Make `dir` exist (creating missing parts) and make it the working directory.
    fn ensure_dir(&mut self, dir: &str) -> Result<(), String>;
    /// Upload `local` into the working directory under `name`.
    fn upload_from(&mut self, local: &Path, name: &str) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadResult {
    pub local_path: String,
    /// Remote path on success, error text on failure.
    pub outcome: Result<String, String>,
}

impl UploadResult {
    pub fn is_ok(&self) -> bool {
        self.outcome.is_ok()
    }
}

/// Upload every file into `remote_dir` under its base name.
///
/// Failing to prepare `remote_dir` aborts the batch (`Err`). A problem with one
/// file (missing, unreadable, rejected by the server, same base name as an earlier
/// file) is recorded in its result and the batch carries on.
pub fn upload_files<C: FtpClient>(
    client: &mut C,
    local_paths: &[String],
    remote_dir: &str,
) -> Result<Vec<UploadResult>, String> {
    client.ensure_dir(remote_dir)?;

    let dir = remote_dir.trim_end_matches('/');
    let mut names = HashSet::new();
    let mut results = Vec::with_capacity(local_paths.len());

    for local in local_paths {
        let path = Path::new(local);
        let outcome = (|| {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("Not a file path: {local}"))?;
            if !path.is_file() {
                return Err(format!("File not found: {local}"));
            }
            // Files go to the remote directory by base name, so two arguments with
            // the same base name would silently overwrite each other.
            if !names.insert(name.to_string()) {
                return Err(format!(
                    "Duplicate file name in this batch: {name} (an earlier argument already uses it)"
                ));
            }
            client.upload_from(path, name)?;
            Ok(format!("{dir}/{name}"))
        })();
        results.push(UploadResult { local_path: local.clone(), outcome });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[derive(Default)]
    struct Mock {
        ensured: Vec<String>,
        uploaded: Vec<String>,
        fail_on: Option<String>,
        fail_ensure: bool,
    }

    impl FtpClient for Mock {
        fn ensure_dir(&mut self, dir: &str) -> Result<(), String> {
            if self.fail_ensure {
                return Err("550 cannot create".into());
            }
            self.ensured.push(dir.into());
            Ok(())
        }
        fn upload_from(&mut self, _local: &Path, name: &str) -> Result<(), String> {
            if self.fail_on.as_deref() == Some(name) {
                return Err("550 denied".into());
            }
            self.uploaded.push(name.into());
            Ok(())
        }
    }

    fn paths(t: &TempDir, names: &[&str]) -> Vec<String> {
        names.iter().map(|n| t.path().join(n).to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn ensures_the_remote_dir_exactly_once_for_the_batch() {
        let t = TempDir::new();
        t.file("a.png", "x");
        t.file("b.png", "x");
        let mut m = Mock::default();
        upload_files(&mut m, &paths(&t, &["a.png", "b.png"]), "/images").unwrap();
        assert_eq!(m.ensured, ["/images"]);
    }

    #[test]
    fn uploads_every_file_by_base_name_in_order() {
        let t = TempDir::new();
        t.file("a.png", "x");
        t.file("sub/b.png", "x");
        let mut m = Mock::default();
        let r = upload_files(&mut m, &paths(&t, &["a.png", "sub/b.png"]), "/images").unwrap();
        assert_eq!(m.uploaded, ["a.png", "b.png"]);
        assert_eq!(r[0].outcome, Ok("/images/a.png".to_string()));
        assert_eq!(r[1].outcome, Ok("/images/b.png".to_string()));
    }

    #[test]
    fn a_missing_file_fails_alone_and_is_never_sent() {
        let t = TempDir::new();
        t.file("a.png", "x");
        let mut m = Mock::default();
        let r = upload_files(&mut m, &paths(&t, &["nope.png", "a.png"]), "/i").unwrap();
        assert!(!r[0].is_ok() && r[1].is_ok());
        assert!(r[0].outcome.clone().unwrap_err().starts_with("File not found"));
        assert_eq!(m.uploaded, ["a.png"]);
    }

    #[test]
    fn a_directory_is_not_a_file() {
        let t = TempDir::new();
        std::fs::create_dir(t.path().join("d")).unwrap();
        let mut m = Mock::default();
        let r = upload_files(&mut m, &paths(&t, &["d"]), "/i").unwrap();
        assert!(!r[0].is_ok());
        assert!(m.uploaded.is_empty());
    }

    #[test]
    fn an_upload_error_is_recorded_and_the_batch_continues() {
        let t = TempDir::new();
        t.file("a.png", "x");
        t.file("b.png", "x");
        let mut m = Mock { fail_on: Some("a.png".into()), ..Mock::default() };
        let r = upload_files(&mut m, &paths(&t, &["a.png", "b.png"]), "/i").unwrap();
        assert_eq!(r[0].outcome, Err("550 denied".to_string()));
        assert!(r[1].is_ok());
    }

    #[test]
    fn two_files_with_the_same_base_name_do_not_overwrite_each_other() {
        let t = TempDir::new();
        t.file("one/logo.png", "1");
        t.file("two/logo.png", "2");
        let mut m = Mock::default();
        let r = upload_files(&mut m, &paths(&t, &["one/logo.png", "two/logo.png"]), "/i").unwrap();
        assert!(r[0].is_ok());
        assert!(r[1].outcome.clone().unwrap_err().starts_with("Duplicate file name"));
        assert_eq!(m.uploaded, ["logo.png"]);
    }

    #[test]
    fn joins_cleanly_when_the_remote_dir_has_a_trailing_slash_or_is_the_root() {
        let t = TempDir::new();
        t.file("a.png", "x");
        let mut m = Mock::default();
        let p = paths(&t, &["a.png"]);
        assert_eq!(upload_files(&mut m, &p, "/images/").unwrap()[0].outcome, Ok("/images/a.png".to_string()));
        assert_eq!(upload_files(&mut m, &p, "/").unwrap()[0].outcome, Ok("/a.png".to_string()));
    }

    #[test]
    fn failing_to_prepare_the_remote_dir_aborts_the_batch() {
        let t = TempDir::new();
        t.file("a.png", "x");
        let mut m = Mock { fail_ensure: true, ..Mock::default() };
        assert_eq!(upload_files(&mut m, &paths(&t, &["a.png"]), "/i").unwrap_err(), "550 cannot create");
        assert!(m.uploaded.is_empty());
    }
}
