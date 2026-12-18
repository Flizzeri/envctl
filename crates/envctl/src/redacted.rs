//! Reading the host file of each redacted mount, so `plan` refuses a file
//! that redaction could not read before anything changes. See
//! `docs/redaction.md`.

use crate::desired::DMount;
use crate::report::{ErrorItem, WarningItem};
use envctl_config::{EnvVarName, redact, shown_but_absent};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// What reading a file went wrong with.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("it is a symbolic link; refused")]
    Symlink,
    #[error("it is not a regular file; refused")]
    NotRegular,
    #[error("cannot read it: {0}")]
    Io(std::io::Error),
}

/// The most redaction accepts, in bytes (1 MiB).
pub(crate) const MAX_BYTES: usize = 1024 * 1024;

/// The file's first `max + 1` bytes at most. It must be a regular file and
/// not a symbolic link, and what is opened must be what was checked.
pub fn read_capped(path: &Path, max: usize) -> Result<Vec<u8>, ReadError> {
    let before = std::fs::symlink_metadata(path).map_err(ReadError::Io)?;
    if before.file_type().is_symlink() {
        return Err(ReadError::Symlink);
    }
    if !before.is_file() {
        return Err(ReadError::NotRegular);
    }
    let file = std::fs::File::open(path).map_err(ReadError::Io)?;
    let opened = file.metadata().map_err(ReadError::Io)?;
    if !opened.is_file() || (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err(ReadError::NotRegular);
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(ReadError::Io)?;
    Ok(bytes)
}

/// Read and redact every redacted mount's file, discarding the copies. The
/// warnings are for names shown but never assigned.
pub fn check(mounts: &[DMount]) -> Result<Vec<WarningItem>, Vec<ErrorItem>> {
    let mut warnings = Vec::new();
    for mount in mounts {
        let DMount::Redacted { at, host, show } = mount else {
            continue;
        };
        let path = format!("mount at {at}");
        let refuse = |why: &dyn std::fmt::Display| {
            vec![ErrorItem::refused(
                &path,
                format!("the redacted mount at `{at}` is refused: its file `{host}`: {why}"),
            )]
        };
        let show = show
            .iter()
            .map(|s| EnvVarName::new(s))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| refuse(&e))?;
        let bytes = read_capped(Path::new(host), MAX_BYTES).map_err(|e| refuse(&e))?;
        redact(&bytes, &show).map_err(|e| refuse(&e))?;
        for name in shown_but_absent(&bytes, &show) {
            warnings.push(WarningItem {
                path: path.clone(),
                message: format!(
                    "`{}` is listed in `show`, but the file never assigns it",
                    name.as_str()
                ),
            });
        }
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_regular_file_is_read_up_to_the_cap_plus_one() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        std::fs::write(&p, "A=12345678").unwrap();
        assert_eq!(read_capped(&p, 100).unwrap(), b"A=12345678");
        assert_eq!(read_capped(&p, 4).unwrap(), b"A=123");
    }

    #[test]
    fn a_symlink_a_folder_and_a_missing_file_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::write(&real, "A=1").unwrap();
        let link = t.path().join("link");
        symlink(&real, &link).unwrap();
        assert!(matches!(read_capped(&link, 10), Err(ReadError::Symlink)));
        assert!(matches!(
            read_capped(t.path(), 10),
            Err(ReadError::NotRegular)
        ));
        assert!(matches!(
            read_capped(&t.path().join("nope"), 10),
            Err(ReadError::Io(_))
        ));
    }
}
