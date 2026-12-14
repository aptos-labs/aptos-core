// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Overlay resolution for Verex expectations.
//!
//! Expectations for sources inside `$APTOS_CORE_ROOT` live under
//! `$VEREX_ROOT/overlay/aptos-core/`, mirroring paths relative to
//! `$APTOS_CORE_ROOT`. Ordinary `.exp` expectations opt in individually when
//! their mirrored file exists. Move Prover `.lean_exp` baselines use the
//! directory rule below.
//!
//! `.lean_exp` lookup rule (by directory):
//! - Let `D` be the directory of the Move source relative to `$APTOS_CORE_ROOT`
//!   (checked by canonicalized path components).
//! - If `$VEREX_ROOT/overlay/aptos-core/D` is an **authoritative** overlay
//!   directory (it exists as a directory and directly holds either `.overlay`
//!   or a direct `.lean_exp` / `.proof.lean` companion file):
//!   - a stale `<stem>.lean_exp` beside the source in `aptos-core` is an error
//!     naming both the stale file and its overlay destination, never read;
//!   - the baseline path is `$VEREX_ROOT/overlay/aptos-core/D/<stem>.lean_exp`
//!     (missing means "expect no errors").
//! - Otherwise (non-overlayed directory, intermediate parent-only directory, or
//!   source outside `$APTOS_CORE_ROOT`), reads use `<source_dir>/<stem>.lean_exp`
//!   beside the source as before.
//! - Every write (`UB=1` / `UPBL=1` / `UPDATE_BASELINE=1`) for a source inside
//!   `$APTOS_CORE_ROOT` targets the overlay, creating the overlay directory
//!   with its `.overlay` marker on first write and preserving `.overlay` when
//!   removing a now-clean baseline.

use crate::roots;
use anyhow::{bail, Context, Result};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

/// Relative path of the `aptos-core` mirror inside `$VEREX_ROOT`.
pub const OVERLAY_APTOS_CORE_REL: &str = "overlay/aptos-core";

/// Marker file keeping an overlayed directory tracked in git when it holds no
/// `.lean_exp` or `.proof.lean` files.
pub const OVERLAY_MARKER: &str = ".overlay";

/// Extension of Verex Move Prover baseline files.
pub const LEAN_EXP_EXT: &str = "lean_exp";

/// Resolves an ordinary `.exp` expectation path, using its file-by-file Verex
/// shadow when `VEREX_ROOT` is set. An unset root retains the ordinary path
/// without inspecting either checkout; a set but invalid root is an error.
pub fn resolve_expectation_baseline(
    ordinary_path: &Path,
    aptos_core_root: &Path,
) -> Result<PathBuf> {
    let verex_root = if roots::verex_root_is_set() {
        Some(roots::verex_root()?)
    } else {
        None
    };
    resolve_expectation_baseline_with_root(ordinary_path, aptos_core_root, verex_root.as_deref())
}

/// Pure form of [`resolve_expectation_baseline`]. Only a regular mirrored
/// `.exp` file opts in; update mode deliberately has no role in this choice.
fn resolve_expectation_baseline_with_root(
    ordinary_path: &Path,
    aptos_core_root: &Path,
    verex_root: Option<&Path>,
) -> Result<PathBuf> {
    let Some(verex_root) = verex_root else {
        return Ok(ordinary_path.to_path_buf());
    };
    let canonical_aptos_root = fs::canonicalize(aptos_core_root).with_context(|| {
        format!(
            "failed to canonicalize aptos-core root {}",
            aptos_core_root.display()
        )
    })?;
    let canonical_verex_root = fs::canonicalize(verex_root)
        .with_context(|| format!("failed to canonicalize verex root {}", verex_root.display()))?;
    let absolute_ordinary = if ordinary_path.exists() {
        fs::canonicalize(ordinary_path).with_context(|| {
            format!(
                "failed to canonicalize expectation path {}",
                ordinary_path.display()
            )
        })?
    } else {
        let raw_parent = match ordinary_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let file_name = ordinary_path.file_name().with_context(|| {
            format!(
                "expectation path {} has no file name",
                ordinary_path.display()
            )
        })?;
        fs::canonicalize(raw_parent)
            .with_context(|| {
                format!(
                    "failed to canonicalize expectation directory {}",
                    raw_parent.display()
                )
            })?
            .join(file_name)
    };

    // Component-boundary check: an expectation outside this aptos-core
    // checkout never acquires an overlay meaning.
    let Ok(relative) = absolute_ordinary.strip_prefix(&canonical_aptos_root) else {
        return Ok(ordinary_path.to_path_buf());
    };
    let overlay = canonical_verex_root
        .join(OVERLAY_APTOS_CORE_REL)
        .join(relative);
    match fs::metadata(&overlay) {
        Ok(meta) if meta.is_file() => Ok(overlay),
        Ok(_) => Ok(ordinary_path.to_path_buf()),
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                || err.kind() == std::io::ErrorKind::NotADirectory =>
        {
            Ok(ordinary_path.to_path_buf())
        },
        Err(err) => Err(err)
            .with_context(|| format!("failed to inspect expectation shadow {}", overlay.display())),
    }
}

/// Returns `Ok(true)` iff `overlay_dir` is an authoritative overlay directory:
/// it exists as a directory and directly holds either `.overlay` or at least
/// one companion file (`.lean_exp` or `.proof.lean`) as a regular file
/// (following symlinks; FIFOs, directories, and dangling symlinks do not count).
/// Missing overlay directories return `Ok(false)`; directory-inspection errors
/// (e.g. list-denied permissions) are propagated rather than silently falling
/// back beside the source.
pub fn is_overlayed_dir(overlay_dir: &Path) -> Result<bool> {
    let dir_meta = match fs::metadata(overlay_dir) {
        Ok(meta) => meta,
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                || err.kind() == std::io::ErrorKind::NotADirectory =>
        {
            return Ok(false);
        },
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "failed to inspect overlay directory {}",
                    overlay_dir.display()
                )
            });
        },
    };
    if !dir_meta.is_dir() {
        return Ok(false);
    }
    let entries = fs::read_dir(overlay_dir)
        .with_context(|| format!("failed to read overlay directory {}", overlay_dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| {
            format!(
                "failed to enumerate overlay directory {}",
                overlay_dir.display()
            )
        })?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name != OVERLAY_MARKER && !name.ends_with(".lean_exp") && !name.ends_with(".proof.lean")
        {
            continue;
        }
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => return Ok(true),
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to inspect overlay entry {}", path.display())
                });
            },
        }
    }
    Ok(false)
}

/// Resolved `.lean_exp` baseline target for a Move source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeanBaseline {
    /// Filesystem path of the `.lean_exp` file to read or update.
    pub path: PathBuf,
    /// Overlay directory under `$VEREX_ROOT/overlay/aptos-core/` when `path`
    /// lives in the overlay (`None` for non-overlayed reads and sources outside
    /// `$APTOS_CORE_ROOT`).
    pub overlay_dir: Option<PathBuf>,
}

impl LeanBaseline {
    /// Runs `apply` to write or remove an updated baseline file, maintaining
    /// the directory's `.overlay` marker whenever the target is in the overlay:
    /// - writing a non-empty baseline creates the overlay directory and its
    ///   `.overlay` marker (making the directory authoritative from then on);
    /// - removing a now-clean baseline (or updating inside an already-overlayed
    ///   directory) keeps `.overlay` present so git never drops the directory.
    pub fn update_with(
        &self,
        is_empty: bool,
        apply: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let existed = self.path.exists();
        let should_mark = match &self.overlay_dir {
            Some(dir) => !is_empty || existed || is_overlayed_dir(dir)?,
            None => false,
        };
        apply(&self.path)?;
        if should_mark {
            if let Some(dir) = &self.overlay_dir {
                ensure_overlay_marker(dir)?;
            }
        }
        Ok(())
    }
}

/// Ensures `overlay_dir` and its `.overlay` marker file exist.
pub fn ensure_overlay_marker(overlay_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(overlay_dir).with_context(|| {
        format!(
            "failed to create overlay directory {}",
            overlay_dir.display()
        )
    })?;
    let marker = overlay_dir.join(OVERLAY_MARKER);
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&marker)
        .with_context(|| format!("failed to create overlay marker {}", marker.display()))?;
    Ok(marker)
}

/// Resolves the `.lean_exp` baseline path for `source_path`.
///
/// This is the single Rust lookup function for Verex `.lean_exp` baselines.
pub fn resolve_lean_baseline(
    source_path: &Path,
    aptos_core_root: &Path,
    verex_root: &Path,
    update_baseline: bool,
) -> Result<LeanBaseline> {
    let canonical_aptos_root = fs::canonicalize(aptos_core_root).with_context(|| {
        format!(
            "failed to canonicalize aptos-core root {}",
            aptos_core_root.display()
        )
    })?;
    let canonical_verex_root = fs::canonicalize(verex_root)
        .with_context(|| format!("failed to canonicalize verex root {}", verex_root.display()))?;
    if !source_path.is_file() {
        bail!("expected a Move source file, got {}", source_path.display());
    }
    let raw_parent = match source_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let source_dir = fs::canonicalize(raw_parent).with_context(|| {
        format!(
            "failed to canonicalize Move source directory {}",
            raw_parent.display()
        )
    })?;
    let file_name = source_path
        .file_name()
        .with_context(|| format!("Move source {} has no file name", source_path.display()))?;
    let baseline_name = Path::new(file_name).with_extension(LEAN_EXP_EXT);
    let beside_source = source_dir.join(&baseline_name);

    // Component-boundary check: Path::strip_prefix compares path components,
    // never bare string prefixes.
    let Ok(rel_dir) = source_dir.strip_prefix(&canonical_aptos_root) else {
        return Ok(LeanBaseline {
            path: beside_source,
            overlay_dir: None,
        });
    };

    let overlay_rel_dir = Path::new(OVERLAY_APTOS_CORE_REL).join(rel_dir);
    let overlay_dir = canonical_verex_root.join(&overlay_rel_dir);
    let overlay_file = overlay_dir.join(&baseline_name);
    let overlay_rel_file = overlay_rel_dir.join(&baseline_name);

    if is_overlayed_dir(&overlay_dir)? {
        if beside_source.symlink_metadata().is_ok() {
            bail!(
                "stale lean baseline in aptos-core for overlayed directory: {} \
                 (remove it; baselines for this directory belong at {} under VEREX_ROOT, i.e. {})",
                beside_source.display(),
                overlay_rel_file.display(),
                overlay_file.display(),
            );
        }
        return Ok(LeanBaseline {
            path: overlay_file,
            overlay_dir: Some(overlay_dir),
        });
    }

    if update_baseline {
        Ok(LeanBaseline {
            path: overlay_file,
            overlay_dir: Some(overlay_dir),
        })
    } else {
        Ok(LeanBaseline {
            path: beside_source,
            overlay_dir: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let base = std::env::temp_dir();
            let pid = std::process::id();
            loop {
                let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = base.join(format!("move-model-exchange-overlay-{label}-{pid}-{id}"));
                match fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("create temp test dir {}: {err}", path.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct Fixture {
        _temp: TempDir,
        root: PathBuf,
        aptos: PathBuf,
        verex: PathBuf,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let temp = TempDir::new(label);
            let root = fs::canonicalize(&temp.path).unwrap();
            let aptos = root.join("aptos-core");
            let verex = root.join("verex");
            fs::create_dir_all(&aptos).unwrap();
            fs::create_dir_all(&verex).unwrap();
            Self {
                _temp: temp,
                root,
                aptos,
                verex,
            }
        }

        fn write_aptos(&self, rel: &str, contents: &str) -> PathBuf {
            let path = self.aptos.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }

        fn write_overlay(&self, rel: &str, contents: &str) -> PathBuf {
            let path = self.verex.join(OVERLAY_APTOS_CORE_REL).join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }
    }

    fn apply_baseline_write(path: &Path, text: &str) -> Result<()> {
        if !text.is_empty() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, text)?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn expectation_shadow_is_file_scoped_and_shared_by_compare_ub_and_upbl() {
        let fx = Fixture::new("expectation-shadow");
        let rel = "third_party/move/move-compiler-v2/transactional-tests/tests/verex/closures.exp";
        let aptos_exp = fx.write_aptos(rel, "aptos-copy\n");
        let overlay_exp = fx.write_overlay(rel, "shadow\n");

        for (index, update_mode) in [None, Some("UB"), Some("UPBL")].into_iter().enumerate() {
            let resolved =
                resolve_expectation_baseline_with_root(&aptos_exp, &fx.aptos, Some(&fx.verex))
                    .unwrap();
            assert_eq!(resolved, overlay_exp, "mode={update_mode:?}");
            if let Some(mode) = update_mode {
                let updated = format!("updated by {mode}\n");
                apply_baseline_write(&resolved, &updated).unwrap();
                assert_eq!(fs::read_to_string(&overlay_exp).unwrap(), updated);
            } else {
                assert_eq!(fs::read_to_string(&resolved).unwrap(), "shadow\n");
            }
            assert_eq!(
                fs::read_to_string(&aptos_exp).unwrap(),
                "aptos-copy\n",
                "aptos-core changed at control {index}"
            );
        }

        // Neither UB nor UPBL opts in an unshadowed neighbor, including the
        // framework's ordinary Boogie counter-model expectation.
        let counter_rel = "aptos-move/framework/tests/counter_model/sources/counter_model.exp";
        let counter_exp = fx.write_aptos(counter_rel, "counter-model\n");
        for update_mode in [None, Some("UB"), Some("UPBL")] {
            let resolved =
                resolve_expectation_baseline_with_root(&counter_exp, &fx.aptos, Some(&fx.verex))
                    .unwrap();
            assert_eq!(resolved, counter_exp, "mode={update_mode:?}");
        }

        // Just an update request cannot create a new shadow target.
        let sibling_rel =
            "third_party/move/move-compiler-v2/transactional-tests/tests/verex/calls.exp";
        let sibling_exp = fx.write_aptos(sibling_rel, "sibling\n");
        for update_mode in [Some("UB"), Some("UPBL")] {
            let resolved =
                resolve_expectation_baseline_with_root(&sibling_exp, &fx.aptos, Some(&fx.verex))
                    .unwrap();
            assert_eq!(resolved, sibling_exp, "mode={update_mode:?}");
        }
    }

    #[test]
    fn expectation_without_verex_root_keeps_ordinary_path() {
        let fx = Fixture::new("expectation-no-root");
        let rel = "aptos-move/framework/tests/move_prover_tests.exp";
        let aptos_exp = fx.write_aptos(rel, "ordinary\n");
        fx.write_overlay(rel, "unused shadow\n");
        let missing_roots = fx.root.join("roots-need-not-exist-when-unset");

        assert_eq!(
            resolve_expectation_baseline_with_root(&aptos_exp, &missing_roots, None).unwrap(),
            aptos_exp
        );
    }

    #[test]
    fn non_regular_expectation_shadow_does_not_opt_in() {
        let fx = Fixture::new("expectation-non-regular");
        let rel = "tests/verex/example.exp";
        let aptos_exp = fx.write_aptos(rel, "ordinary\n");
        let overlay_exp = fx.verex.join(OVERLAY_APTOS_CORE_REL).join(rel);
        fs::create_dir_all(&overlay_exp).unwrap();

        assert_eq!(
            resolve_expectation_baseline_with_root(&aptos_exp, &fx.aptos, Some(&fx.verex),)
                .unwrap(),
            aptos_exp
        );
    }

    #[test]
    fn overlayed_dir_reads_overlay_and_missing_means_missing() {
        let fx = Fixture::new("overlayed-read");
        let present = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/functional/a.move",
            "module 0x1::a {}",
        );
        let clean = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/functional/b.move",
            "module 0x1::b {}",
        );
        let expected_present = fx.write_overlay(
            "third_party/move/move-prover/tests/sources/functional/a.lean_exp",
            "overlay diagnostic\n",
        );

        let res_present = resolve_lean_baseline(&present, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(res_present.path, expected_present);
        assert_eq!(
            fs::read_to_string(&res_present.path).unwrap(),
            "overlay diagnostic\n"
        );
        assert_eq!(
            res_present.overlay_dir.as_deref(),
            Some(expected_present.parent().unwrap())
        );

        let res_clean = resolve_lean_baseline(&clean, &fx.aptos, &fx.verex, false).unwrap();
        let expected_clean = fx
            .verex
            .join(OVERLAY_APTOS_CORE_REL)
            .join("third_party/move/move-prover/tests/sources/functional/b.lean_exp");
        assert_eq!(res_clean.path, expected_clean);
        assert!(
            !res_clean.path.exists(),
            "missing overlay baseline must stay missing (no fallback)"
        );
    }

    #[test]
    fn overlayed_dir_with_stale_aptos_baseline_errors_naming_both_paths() {
        let fx = Fixture::new("stale");
        let src = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/functional/stale.move",
            "module 0x1::stale {}",
        );
        let stale = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/functional/stale.lean_exp",
            "stale copy in aptos-core\n",
        );
        // Overlay dir is authoritative even when it holds only `.overlay`.
        fx.write_overlay(
            "third_party/move/move-prover/tests/sources/functional/.overlay",
            "",
        );

        for update_baseline in [false, true] {
            let err = resolve_lean_baseline(&src, &fx.aptos, &fx.verex, update_baseline)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(&stale.display().to_string()),
                "error must name stale aptos-core file (update={update_baseline}): {err}"
            );
            assert!(
                err.contains("overlay/aptos-core/third_party/move/move-prover/tests/sources/functional/stale.lean_exp"),
                "error must name overlay destination (update={update_baseline}): {err}"
            );
        }
    }

    #[test]
    fn non_overlayed_sibling_and_empty_overlay_read_beside_source() {
        let fx = Fixture::new("non-overlayed");
        let func_src = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/functional/f.move",
            "module 0x1::f {}",
        );
        let func_exp = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/functional/f.lean_exp",
            "func beside source\n",
        );
        let reg_src = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/regression/r.move",
            "module 0x1::r {}",
        );
        let reg_exp = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/regression/r.lean_exp",
            "reg beside source\n",
        );

        // With overlay completely empty, reads go beside the source.
        let empty_res = resolve_lean_baseline(&func_src, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(empty_res.path, func_exp);
        assert_eq!(empty_res.overlay_dir, None);

        // Overlay `functional`, leaving sibling `regression` non-overlayed.
        fs::remove_file(&func_exp).unwrap();
        fx.write_overlay(
            "third_party/move/move-prover/tests/sources/functional/.overlay",
            "",
        );

        let sibling_res = resolve_lean_baseline(&reg_src, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(sibling_res.path, reg_exp);
        assert_eq!(sibling_res.overlay_dir, None);
    }

    #[test]
    fn first_write_to_unoverlayed_dir_creates_marker_and_makes_reads_authoritative() {
        let fx = Fixture::new("first-write");
        let src_a = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/newdir/a.move",
            "module 0x1::a {}",
        );
        let src_b = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/newdir/b.move",
            "module 0x1::b {}",
        );
        let aptos_exp_a = src_a.with_extension(LEAN_EXP_EXT);
        let overlay_dir = fx
            .verex
            .join(OVERLAY_APTOS_CORE_REL)
            .join("third_party/move/move-prover/tests/sources/newdir");
        let overlay_marker = overlay_dir.join(OVERLAY_MARKER);
        let overlay_exp_a = overlay_dir.join("a.lean_exp");

        assert!(!overlay_dir.exists());

        // Write mode targets the overlay even before the directory is overlayed.
        let write_target = resolve_lean_baseline(&src_a, &fx.aptos, &fx.verex, true).unwrap();
        assert_eq!(write_target.path, overlay_exp_a);
        assert_eq!(
            write_target.overlay_dir.as_deref(),
            Some(overlay_dir.as_path())
        );

        write_target
            .update_with(false, |p| apply_baseline_write(p, "new error\n"))
            .unwrap();

        assert!(overlay_exp_a.is_file());
        assert_eq!(fs::read_to_string(&overlay_exp_a).unwrap(), "new error\n");
        assert!(
            overlay_marker.is_file(),
            "first write must create .overlay marker"
        );
        assert!(
            !aptos_exp_a.exists(),
            "write must never create a baseline in aptos-core"
        );

        // Subsequent reads now treat the directory as authoritative.
        let read_a = resolve_lean_baseline(&src_a, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(read_a.path, overlay_exp_a);

        // A sibling source in the same directory has no fallback to aptos-core
        // and rejects any stale aptos-core baseline.
        let read_b = resolve_lean_baseline(&src_b, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(read_b.path, overlay_dir.join("b.lean_exp"));
        assert!(!read_b.path.exists());

        let stale_b = fx.write_aptos(
            "third_party/move/move-prover/tests/sources/newdir/b.lean_exp",
            "stale\n",
        );
        let err = resolve_lean_baseline(&src_b, &fx.aptos, &fx.verex, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains(&stale_b.display().to_string()));
        fs::remove_file(&stale_b).unwrap();

        // Removing the last baseline in the directory preserves `.overlay`.
        let remove_target = resolve_lean_baseline(&src_a, &fx.aptos, &fx.verex, true).unwrap();
        remove_target
            .update_with(true, |p| apply_baseline_write(p, ""))
            .unwrap();
        assert!(
            !overlay_exp_a.exists(),
            "now-clean baseline should be removed"
        );
        assert!(
            overlay_marker.is_file(),
            ".overlay marker must stay after removing the last baseline"
        );
        assert!(overlay_dir.is_dir());

        // Directory remains authoritative after the last baseline is removed.
        let read_after_remove = resolve_lean_baseline(&src_a, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(read_after_remove.path, overlay_exp_a);
        assert!(!read_after_remove.path.exists());
    }

    #[test]
    fn source_outside_aptos_core_and_prefix_sibling_keep_beside_source_path() {
        let fx = Fixture::new("outside");

        // User package completely outside aptos-core.
        let user_dir = fx.root.join("user-pkg/sources");
        fs::create_dir_all(&user_dir).unwrap();
        let user_src = user_dir.join("u.move");
        fs::write(&user_src, "module 0xCAFE::u {}").unwrap();
        let user_exp = user_dir.join("u.lean_exp");

        for update in [false, true] {
            let res = resolve_lean_baseline(&user_src, &fx.aptos, &fx.verex, update).unwrap();
            assert_eq!(res.path, user_exp);
            assert_eq!(res.overlay_dir, None);
        }

        // Sibling directory sharing a string prefix with `aptos-core`
        // (`aptos-core-other/...`) must NOT match `aptos-core`.
        let prefix_sibling = fx.root.join("aptos-core-other/tests/sources");
        fs::create_dir_all(&prefix_sibling).unwrap();
        let sib_src = prefix_sibling.join("s.move");
        fs::write(&sib_src, "module 0x1::s {}").unwrap();
        let sib_exp = prefix_sibling.join("s.lean_exp");

        for update in [false, true] {
            let res = resolve_lean_baseline(&sib_src, &fx.aptos, &fx.verex, update).unwrap();
            assert_eq!(res.path, sib_exp);
            assert_eq!(res.overlay_dir, None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_roots_resolve_overlay_consistently() {
        let fx = Fixture::new("symlink-roots");
        let _ = fx.write_aptos("tests/sources/x.move", "module 0x1::x {}");
        let expected = fx.write_overlay("tests/sources/x.lean_exp", "ok\n");

        let aptos_link = fx.root.join("aptos-link");
        let verex_link = fx.root.join("verex-link");
        std::os::unix::fs::symlink(&fx.aptos, &aptos_link).unwrap();
        std::os::unix::fs::symlink(&fx.verex, &verex_link).unwrap();

        let linked_src = aptos_link.join("tests/sources/x.move");
        let res = resolve_lean_baseline(&linked_src, &aptos_link, &verex_link, false).unwrap();
        assert_eq!(res.path, expected);
    }

    #[cfg(unix)]
    #[test]
    fn cross_root_symlinked_source_uses_containing_directory() {
        let fx = Fixture::new("symlink-source");
        let inside_target = fx.write_aptos("tests/sources/inside.move", "module 0x1::inside {}");
        fx.write_overlay("tests/sources/.overlay", "");

        let outside_dir = fx.root.join("outside");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_target = outside_dir.join("outside.move");
        fs::write(&outside_target, "module 0x1::outside {}").unwrap();

        // Symlink inside an overlayed aptos-core directory pointing outside:
        // uses its containing directory (overlayed) and symlink stem.
        let link_in = fx.aptos.join("tests/sources/link_in.move");
        std::os::unix::fs::symlink(&outside_target, &link_in).unwrap();
        let expected_in = fx.write_overlay("tests/sources/link_in.lean_exp", "overlay\n");
        let res_in = resolve_lean_baseline(&link_in, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(res_in.path, expected_in);
        assert_eq!(
            res_in.overlay_dir.as_deref(),
            Some(expected_in.parent().unwrap())
        );

        // Symlink outside aptos-core pointing inside an overlayed aptos-core
        // directory: uses its containing directory (outside) and stays beside it.
        let link_out = outside_dir.join("link_out.move");
        std::os::unix::fs::symlink(&inside_target, &link_out).unwrap();
        let res_out = resolve_lean_baseline(&link_out, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(res_out.path, outside_dir.join("link_out.lean_exp"));
        assert_eq!(res_out.overlay_dir, None);
    }

    #[test]
    fn parent_only_overlay_dir_is_not_authoritative_while_marked_empty_and_companion_dirs_are() {
        let fx = Fixture::new("parent-only");
        // Overlay only a deep child directory (`tests/sources/functional/.overlay`),
        // which creates intermediate parent directories (`tests/sources`, `tests`).
        fx.write_overlay("tests/sources/functional/.overlay", "");
        let parent_ov = fx.verex.join(OVERLAY_APTOS_CORE_REL).join("tests/sources");
        let child_ov = parent_ov.join("functional");
        assert!(parent_ov.is_dir());
        assert!(!is_overlayed_dir(&parent_ov).unwrap());
        assert!(is_overlayed_dir(&child_ov).unwrap());

        // A source in the parent-only directory keeps its beside-source baseline
        // (never flagged as stale, never redirected to the overlay).
        let parent_src = fx.write_aptos("tests/sources/top.move", "module 0x1::top {}");
        let parent_exp = fx.write_aptos("tests/sources/top.lean_exp", "beside source\n");
        let parent_res = resolve_lean_baseline(&parent_src, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(parent_res.path, parent_exp);
        assert_eq!(parent_res.overlay_dir, None);

        // Clean update (`is_empty = true`) on an absent overlay baseline in a
        // parent-only dir must NOT spuriously create `.overlay` there.
        let clean_parent_src = fx.write_aptos("tests/sources/clean.move", "module 0x1::clean {}");
        let clean_target =
            resolve_lean_baseline(&clean_parent_src, &fx.aptos, &fx.verex, true).unwrap();
        clean_target
            .update_with(true, |p| apply_baseline_write(p, ""))
            .unwrap();
        assert!(!parent_ov.join(OVERLAY_MARKER).exists());

        // Marked empty child directory stays authoritative (missing means missing,
        // stale copy beside source is rejected).
        let child_src = fx.write_aptos("tests/sources/functional/a.move", "module 0x1::a {}");
        let child_res = resolve_lean_baseline(&child_src, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(child_res.path, child_ov.join("a.lean_exp"));
        assert!(!child_res.path.exists());
        assert_eq!(child_res.overlay_dir.as_deref(), Some(child_ov.as_path()));

        // A directory holding only a direct `.proof.lean` companion (no `.overlay`)
        // is also authoritative.
        let companion_src =
            fx.write_aptos("tests/sources/companion_only/b.move", "module 0x1::b {}");
        fx.write_overlay("tests/sources/companion_only/b.proof.lean", "-- proof\n");
        let companion_ov = parent_ov.join("companion_only");
        assert!(is_overlayed_dir(&companion_ov).unwrap());
        let companion_res =
            resolve_lean_baseline(&companion_src, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(companion_res.path, companion_ov.join("b.lean_exp"));
        assert!(!companion_res.path.exists());
        assert_eq!(
            companion_res.overlay_dir.as_deref(),
            Some(companion_ov.as_path())
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_marker_is_not_authoritative_and_list_denied_dir_propagates_error() {
        use std::{os::unix::fs::PermissionsExt, process::Command};

        let fx = Fixture::new("fifo-and-denied");

        // A directory holding only a FIFO named `.overlay` is NOT authoritative.
        let fifo_src = fx.write_aptos("tests/sources/fifo_only/f.move", "module 0x1::f {}");
        let fifo_exp = fx.write_aptos("tests/sources/fifo_only/f.lean_exp", "beside fifo\n");
        let fifo_ov = fx
            .verex
            .join(OVERLAY_APTOS_CORE_REL)
            .join("tests/sources/fifo_only");
        fs::create_dir_all(&fifo_ov).unwrap();
        let status = Command::new("mkfifo")
            .arg(fifo_ov.join(OVERLAY_MARKER))
            .status()
            .unwrap();
        assert!(status.success(), "mkfifo failed");
        assert!(!is_overlayed_dir(&fifo_ov).unwrap());
        let fifo_res = resolve_lean_baseline(&fifo_src, &fx.aptos, &fx.verex, false).unwrap();
        assert_eq!(fifo_res.path, fifo_exp);
        assert_eq!(fifo_res.overlay_dir, None);

        // A search-only (list-denied, mode 0o111) overlay directory propagates
        // its read error instead of silently falling back beside source.
        let denied_src = fx.write_aptos("tests/sources/list_denied/d.move", "module 0x1::d {}");
        let _denied_exp = fx.write_aptos("tests/sources/list_denied/d.lean_exp", "beside\n");
        fx.write_overlay("tests/sources/list_denied/.overlay", "");
        let denied_ov = fx
            .verex
            .join(OVERLAY_APTOS_CORE_REL)
            .join("tests/sources/list_denied");
        fs::set_permissions(&denied_ov, fs::Permissions::from_mode(0o111)).unwrap();
        let res = resolve_lean_baseline(&denied_src, &fx.aptos, &fx.verex, false);
        fs::set_permissions(&denied_ov, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            res.is_err(),
            "list-denied overlay dir must propagate error, got {res:?}"
        );
    }
}
