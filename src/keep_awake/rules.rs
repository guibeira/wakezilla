//! `keep-awake.toml`: the only copy of the rules.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use wakezilla_common::{KeepAwakeErrorCode, KeepAwakeRules, UpdateKeepAwake};

use super::Error;

const ABSENT: &str = "absent";

#[derive(Debug)]
pub struct RulesFile {
    path: PathBuf,
    pub rules: KeepAwakeRules,
    /// SHA-256 of the loaded bytes, or `absent`.
    pub revision: String,
    pub error: Option<String>,
}

impl RulesFile {
    /// A broken file never stops the service. It keeps the defaults and the error.
    pub fn load(path: PathBuf) -> Self {
        let (revision, parsed) = match read(&path) {
            Ok(None) => (ABSENT.to_owned(), Ok(KeepAwakeRules::default())),
            Ok(Some(bytes)) => (revision(&bytes), parse(&bytes)),
            Err(error) => (ABSENT.to_owned(), Err(error.to_string())),
        };
        let (rules, error) = match parsed {
            Ok(rules) => (rules, None),
            Err(error) => {
                tracing::warn!("{} has an error: {error}", path.display());
                (KeepAwakeRules::default(), Some(error))
            }
        };
        Self {
            path,
            rules,
            revision,
            error,
        }
    }

    pub fn save(&mut self, update: UpdateKeepAwake) -> Result<(), Error> {
        update.rules.validate().map_err(Error::Invalid)?;
        let contents = toml::to_string_pretty(&update.rules)
            .map_err(|error| Error::Invalid(error.to_string()))?;
        if self.error.is_some() {
            return Err(needs_attention(
                "keep-awake.toml has an error. Correct it and restart the client service",
            ));
        }
        if update.revision != self.revision {
            return Err(Error::Conflict(
                KeepAwakeErrorCode::StaleRevision,
                "The rules changed since you opened them",
            ));
        }
        // A save runs as root, so it must not go to a place that another user can choose.
        if self.path.is_symlink() {
            return Err(needs_attention(
                "keep-awake.toml is a link. Edit the real file and restart the client service",
            ));
        }
        let on_disk = read(&self.path)
            .map(|bytes| bytes.map_or_else(|| ABSENT.to_owned(), |bytes| revision(&bytes)));
        if on_disk.ok().as_ref() != Some(&self.revision) {
            return Err(needs_attention(
                "keep-awake.toml was edited by hand. Restart the client service to load it",
            ));
        }
        replace(&self.path, contents.as_bytes()).map_err(Error::Write)?;
        self.revision = revision(contents.as_bytes());
        self.rules = update.rules;
        Ok(())
    }
}

fn needs_attention(message: &'static str) -> Error {
    Error::Conflict(KeepAwakeErrorCode::FileNeedsAttention, message)
}

fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        // The rules can be on a disk that is not there yet, so a broken link is an error.
        Err(error) if error.kind() == ErrorKind::NotFound && !path.is_symlink() => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse(bytes: &[u8]) -> Result<KeepAwakeRules, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let rules: KeepAwakeRules = toml::from_str(text).map_err(|error| {
        // The full error shows the line itself, and the file can be private.
        let before = error.span().and_then(|span| text.get(..span.start));
        let line = before.unwrap_or_default().matches('\n').count() + 1;
        format!("line {line}: {}", error.message())
    })?;
    rules.validate()?;
    Ok(rules)
}

fn revision(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn replace(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(contents)?;
    // No secret here, and the owner may want to read it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wakezilla_common::ProcessRule;

    fn with_rule(name: &str) -> KeepAwakeRules {
        KeepAwakeRules {
            grace_minutes: 5,
            respect_system_locks: false,
            process: vec![ProcessRule {
                name: name.into(),
                args_contains: Some("a \"quoted\" text".into()),
                min_io_kbps: Some(50),
            }],
        }
    }

    fn save(file: &mut RulesFile, rules: KeepAwakeRules) -> Result<(), Error> {
        file.save(UpdateKeepAwake {
            revision: file.revision.clone(),
            rules,
        })
    }

    #[test]
    fn saved_rules_load_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/keep-awake.toml");
        let mut file = RulesFile::load(path.clone());
        assert_eq!(file.revision, "absent");
        assert_eq!(file.rules, KeepAwakeRules::default());
        assert_eq!(file.error, None);

        save(&mut file, with_rule("one")).unwrap();
        save(&mut file, with_rule("two")).unwrap();

        let loaded = RulesFile::load(path.clone());
        assert_eq!(loaded.rules, with_rule("two"));
        assert_eq!(loaded.revision, file.revision);
        assert_eq!(loaded.revision.len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644);
        }
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file stays");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_read_but_never_saved() {
        let (dir, owner) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (link, real) = (
            dir.path().join("keep-awake.toml"),
            owner.path().join("my-rules.toml"),
        );
        std::fs::write(&real, "grace_minutes = 3").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mut file = RulesFile::load(link.clone());
        assert_eq!(file.rules.grace_minutes, 3);
        assert!(matches!(
            save(&mut file, with_rule("one")),
            Err(Error::Conflict(KeepAwakeErrorCode::FileNeedsAttention, _))
        ));
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"grace_minutes = 3");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("keep-awake.toml");
        std::os::unix::fs::symlink(dir.path().join("missing.toml"), &link).unwrap();
        let mut file = RulesFile::load(link.clone());
        assert!(file.error.is_some());
        assert!(save(&mut file, with_rule("one")).is_err());
        assert!(link.is_symlink());
    }

    #[test]
    fn rules_that_toml_cannot_hold_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep-awake.toml");
        let mut rules = with_rule("one");
        rules.process[0].min_io_kbps = Some(u64::MAX);
        let result = save(&mut RulesFile::load(path.clone()), rules);
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert!(!path.exists());
    }

    /// Every program on this computer can read the error, and the file can be a link.
    #[test]
    fn an_error_names_the_line_but_does_not_show_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep-awake.toml");
        for (text, start) in [
            ("grace_minutes = 5\nroot:$y$secret:1::\n", "line 2: "),
            ("grace_minuts = 5\n", "line 1: unknown field"),
        ] {
            std::fs::write(&path, text).unwrap();
            let error = RulesFile::load(path.clone()).error.unwrap();
            assert!(error.starts_with(start), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = RulesFile::load(dir.path().to_owned());
        assert!(file.error.is_some());
    }
}
