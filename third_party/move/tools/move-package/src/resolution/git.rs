// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::source_package::parsed_manifest::PackageName;
use anyhow::bail;
use std::process::{Command, Stdio};

/// Rejects a manifest-supplied value that `git` would parse as a command-line
/// option rather than a positional repository URL or revision. Dependency
/// manifests control these strings, and git treats any leading-dash positional
/// (for example `--upload-pack=...` or `--config=...`) as an option, so a crafted
/// `git`/`rev` entry would inject arbitrary git options into the child process.
/// Legitimate URLs and revisions never begin with `-`.
fn ensure_not_option_like(value: &str, kind: &str) -> anyhow::Result<()> {
    if value.starts_with('-') {
        bail!(
            "refusing to pass {} '{}' to git: a leading '-' is parsed as a command-line option",
            kind,
            value
        );
    }
    Ok(())
}

pub(crate) fn confirm_git_available() -> anyhow::Result<()> {
    match Command::new("git").arg("--version").output() {
        Ok(_) => Ok(()),
        Err(e) => {
            if let std::io::ErrorKind::NotFound = e.kind() {
                bail!(
                    "git was not found, confirm you have git installed and it is on your PATH. \
                    Alternatively, skip with --skip-fetch-latest-git-deps"
                );
            } else {
                bail!(
                    "Unexpected error occurred when checking for presence of `git`: {:#}",
                    e
                );
            }
        },
    }
}

pub(crate) fn clone(url: &str, target_path: &str, dep_name: PackageName) -> anyhow::Result<()> {
    ensure_not_option_like(url, "repository URL")?;
    let status = Command::new("git")
        .args(["clone", url, target_path])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| {
            anyhow::anyhow!("Failed to clone Git repository for package '{}'", dep_name)
        })?;
    if !status.success() {
        return Err(anyhow::anyhow!(
            "Failed to clone Git repository for package '{}' | Exit status: {}",
            dep_name,
            status
        ));
    }
    Ok(())
}

pub(crate) fn checkout(repo_path: &str, rev: &str, dep_name: PackageName) -> anyhow::Result<()> {
    ensure_not_option_like(rev, "git revision")?;
    let status = Command::new("git")
        .args(["-C", repo_path, "checkout", rev])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| {
            anyhow::anyhow!(
                "Failed to checkout Git reference '{}' for package '{}'",
                rev,
                dep_name
            )
        })?;
    if !status.success() {
        return Err(anyhow::anyhow!(
            "Failed to checkout Git reference '{}' for package '{}' | Exit status: {}",
            rev,
            dep_name,
            status
        ));
    }
    Ok(())
}

pub(crate) fn fetch_origin(repo_path: &str, dep_name: PackageName) -> anyhow::Result<()> {
    let status = Command::new("git")
        .args([
            "-C",
            repo_path,
            "fetch",
            "origin",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| {
            anyhow::anyhow!(
                "Failed to fetch latest Git state for package '{}', to skip set --skip-fetch-latest-git-deps",
                dep_name
            )
        })?;
    if !status.success() {
        return Err(anyhow::anyhow!(
            "Failed to fetch to latest Git state for package '{}', to skip set --skip-fetch-latest-git-deps | Exit status: {}",
            dep_name,
            status
        ));
    }
    Ok(())
}

pub(crate) fn reset_hard(repo_path: &str, rev: &str, dep_name: PackageName) -> anyhow::Result<()> {
    let status = Command::new("git")
        .args([
            "-C",
            repo_path,
            "reset",
            "--hard",
            &format!("origin/{}", rev)
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| {
            anyhow::anyhow!(
                "Failed to reset to latest Git state '{}' for package '{}', to skip set --skip-fetch-latest-git-deps",
                rev,
                dep_name
            )
        })?;
    if !status.success() {
        return Err(anyhow::anyhow!(
            "Failed to reset to latest Git state '{}' for package '{}', to skip set --skip-fetch-latest-git-deps | Exit status: {}",
            rev,
            dep_name,
            status
        ));
    }
    Ok(())
}

pub(crate) fn find_rev(repo_path: &str, rev: &str) -> anyhow::Result<String> {
    ensure_not_option_like(rev, "git revision")?;
    let output = Command::new("git")
        .args(["-C", repo_path, "rev-parse", "--verify", rev])
        .output()?;
    let status = output.status;
    if !status.success() {
        return Err(anyhow::anyhow!("Exit status: {}", status));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| anyhow::anyhow!("Stdout contains non-UTF8 symbols"))
}

pub(crate) fn find_tag(repo_path: &str, rev: &str) -> anyhow::Result<String> {
    ensure_not_option_like(rev, "git revision")?;
    let output = Command::new("git")
        .args(["-C", repo_path, "tag", "--list", rev])
        .output()?;
    let status = output.status;
    if !status.success() {
        return Err(anyhow::anyhow!("Exit status: {}", status));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| anyhow::anyhow!("Stdout contains non-UTF8 symbols"))
}

#[cfg(test)]
mod tests {
    use super::ensure_not_option_like;

    #[test]
    fn rejects_values_git_would_read_as_options() {
        // A dependency manifest controls these; git would parse each as an option.
        assert!(
            ensure_not_option_like("--upload-pack=touch /tmp/pwned", "repository URL").is_err()
        );
        assert!(
            ensure_not_option_like("--config=protocol.ext.allow=always", "repository URL").is_err()
        );
        assert!(ensure_not_option_like("-c", "git revision").is_err());
        assert!(ensure_not_option_like("--output=/tmp/x", "git revision").is_err());
    }

    #[test]
    fn allows_legitimate_urls_and_revisions() {
        for value in [
            "https://github.com/aptos-labs/aptos-core.git",
            "git@github.com:aptos-labs/aptos-core.git",
            "ssh://git@example.com/repo.git",
            "file:///tmp/local/repo",
            "main",
            "release-1.2",
            "v1.2.3",
            "0f1e2d3c4b5a69788",
        ] {
            assert!(
                ensure_not_option_like(value, "value").is_ok(),
                "rejected {value}"
            );
        }
    }
}
