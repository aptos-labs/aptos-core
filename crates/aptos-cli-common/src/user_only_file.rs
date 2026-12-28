// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Writing files that only their owner may read, such as `.aptos/config.yaml`, which holds
//! private keys.

use crate::{CliError, CliTypedResult};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// Write a User only read / write file
///
/// Writes `bytes` to a new file in the same directory and renames it over `path`, so that
/// `path` holds either its old or its new content, never part of either, even if the CLI is
/// killed or the disk fills up midway. On Unix, the file has mode 0600. If `path` is a
/// symbolic link, the file it points to is replaced and the link stays.
pub fn write_to_user_only_file(path: &Path, name: &str, bytes: &[u8]) -> CliTypedResult<()> {
    let io_error = |err| CliError::IO(name.to_string(), err);
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut file = user_only_temp_file(&target).map_err(io_error)?;
    file.write_all(bytes).map_err(io_error)?;
    file.as_file().sync_all().map_err(io_error)?;
    // On Windows, this replaces `target` with `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`.
    file.persist(&target).map_err(|err| io_error(err.error))?;
    Ok(())
}

/// A new empty file next to `target`, which is deleted unless it is persisted.
fn user_only_temp_file(target: &Path) -> std::io::Result<NamedTempFile> {
    let dir = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        Some(_) | None => PathBuf::from("."),
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".tmp-").suffix(".partial");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o600));
    }
    builder.tempfile_in(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("The directory is readable")
            .map(|entry| {
                entry
                    .expect("Entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn overwriting_replaces_the_content_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().expect("Temp dir");
        let path = dir.path().join("config.yaml");

        write_to_user_only_file(&path, "config", b"first").expect("First write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let readable = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(&path, readable).expect("chmod");
        }
        write_to_user_only_file(&path, "config", b"second").expect("Second write");

        assert_eq!(std::fs::read(&path).expect("Read back"), b"second");
        assert_eq!(file_names(dir.path()), vec!["config.yaml".to_string()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("Metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn writing_through_a_symlink_replaces_its_target() {
        let dir = tempfile::tempdir().expect("Temp dir");
        let target = dir.path().join("target.yaml");
        let link = dir.path().join("config.yaml");
        std::fs::write(&target, b"first").expect("Write target");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        write_to_user_only_file(&link, "config", b"second").expect("Write through link");

        assert!(std::fs::symlink_metadata(&link)
            .expect("Link metadata")
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&target).expect("Read target"), b"second");
        let mut names = file_names(dir.path());
        names.sort();
        assert_eq!(names, vec![
            "config.yaml".to_string(),
            "target.yaml".to_string()
        ]);
    }

    #[test]
    fn a_failed_write_is_an_io_error_named_after_the_file() {
        let dir = tempfile::tempdir().expect("Temp dir");
        let path = dir.path().join("missing").join("config.yaml");

        let error = write_to_user_only_file(&path, "config", b"content").unwrap_err();

        assert!(matches!(error, CliError::IO(ref name, _) if name == "config"));
        assert!(file_names(dir.path()).is_empty());
    }
}
