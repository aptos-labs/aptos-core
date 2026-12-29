// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Versioned profile storage. The legacy CLI cannot interpret or safely rewrite
//! explicit authentication fields. Keep its original file separate and unchanged
//! when upgrading, and never combine two independently writable sources of truth.

use crate::{
    AccountPrivateKey, AccountPublicKey, CliConfig, CliError, CliTypedResult, ProfileConfig,
    APTOS_FOLDER_GIT_IGNORE, GIT_IGNORE,
};
use aptos_crypto::HashValue;
use serde::{
    de::{self, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const LEGACY_YAML: &str = "config.yaml";
const LEGACY_YML: &str = "config.yml";
const V2_FILE: &str = "profiles-v2.yaml";
const LOCK_FILE: &str = ".profiles.lock";
const VERSION: u32 = 2;
const ACTIVE_MARKER_FILE: &str = ".profiles-v2-active";
const IGNORE_RULES: &str = "\n# Aptos versioned profile credentials\n/profiles-v2.yaml\n/.profiles.lock\n/.profiles-v2-active\n/.tmp*\n/config.yaml\n/config.yml\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyFile {
    ConfigYaml,
    ConfigYml,
}

impl LegacyFile {
    fn name(self) -> &'static str {
        match self {
            Self::ConfigYaml => LEGACY_YAML,
            Self::ConfigYml => LEGACY_YML,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacySnapshot {
    file: LegacyFile,
    sha3_256: HashValue,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum Format {
    Legacy(LegacyFile),
    V2 {
        legacy_snapshot: Option<LegacySnapshot>,
    },
}

/// Only paths and digests, never credential bytes.
#[derive(Debug)]
pub(crate) struct StorageSnapshot {
    pub(crate) folder: PathBuf,
    format: Format,
    digest: HashValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionedConfig {
    schema_version: u32,
    #[serde(default, deserialize_with = "deserialize_profiles")]
    profiles: Option<BTreeMap<String, ProfileConfig>>,
    #[serde(default)]
    legacy_snapshot: Option<LegacySnapshot>,
}

#[derive(Serialize)]
struct VersionedConfigRef<'a> {
    schema_version: u32,
    profiles: &'a Option<BTreeMap<String, ProfileConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_snapshot: &'a Option<LegacySnapshot>,
}

/// serde's ordinary BTreeMap adapter accepts duplicate names by keeping the last
/// one. A credential store must reject duplicates instead of silently losing a key.
pub(crate) fn deserialize_profiles<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, ProfileConfig>>, D::Error> {
    struct UniqueProfiles(BTreeMap<String, ProfileConfig>);
    impl<'de> Deserialize<'de> for UniqueProfiles {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct UniqueVisitor;
            impl<'de> Visitor<'de> for UniqueVisitor {
                type Value = UniqueProfiles;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a mapping of uniquely named profiles")
                }
                fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                    let mut profiles = BTreeMap::new();
                    while let Some((name, profile)) = map.next_entry::<String, ProfileConfig>()? {
                        if profiles.insert(name, profile).is_some() {
                            return Err(de::Error::custom("duplicate profile name"));
                        }
                    }
                    Ok(UniqueProfiles(profiles))
                }
            }
            deserializer.deserialize_map(UniqueVisitor)
        }
    }
    Ok(Option::<UniqueProfiles>::deserialize(deserializer)?.map(|profiles| profiles.0))
}

fn io_error(path: &Path, error: io::Error) -> CliError {
    CliError::IO(path.display().to_string(), error)
}

fn invalid(message: &str) -> CliError {
    CliError::CommandArgumentError(message.to_owned())
}

/// A dangling symlink or unreadable file is present, not a reason to fall back.
fn present(path: &Path) -> CliTypedResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

fn legacy_file(folder: &Path) -> CliTypedResult<Option<LegacyFile>> {
    if present(&folder.join(LEGACY_YAML))? {
        Ok(Some(LegacyFile::ConfigYaml))
    } else if present(&folder.join(LEGACY_YML))? {
        Ok(Some(LegacyFile::ConfigYml))
    } else {
        Ok(None)
    }
}

fn v2_activated(folder: &Path) -> CliTypedResult<bool> {
    present(&folder.join(ACTIVE_MARKER_FILE))
}

pub(crate) fn exists(folder: &Path) -> CliTypedResult<bool> {
    Ok(present(&folder.join(V2_FILE))? || v2_activated(folder)? || legacy_file(folder)?.is_some())
}

fn read(path: &Path, allow_symlink: bool) -> CliTypedResult<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
    if !(metadata.is_file() || allow_symlink && metadata.file_type().is_symlink()) {
        return Err(invalid("profile store must be a regular file"));
    }
    if allow_symlink && !fs::metadata(path).map_err(|e| io_error(path, e))?.is_file() {
        return Err(invalid("profile store must point to a regular file"));
    }
    fs::read(path).map_err(|e| io_error(path, e))
}

fn decode<T: for<'de> Deserialize<'de>>(path: &Path, bytes: &[u8]) -> CliTypedResult<T> {
    // Serde errors can contain the invalid key string. Do not echo secrets in
    // diagnostics, logs or telemetry.
    serde_yaml::from_slice(bytes).map_err(|error| {
        let at = error
            .location()
            .map(|loc| format!(" at line {}, column {}", loc.line(), loc.column()))
            .unwrap_or_default();
        CliError::ConfigLoadError(
            path.display().to_string(),
            format!("invalid or unsupported profile schema{at}"),
        )
    })
}

fn validate(config: &CliConfig, strict_legacy: bool) -> CliTypedResult<()> {
    if let Some(profiles) = &config.profiles {
        for profile in profiles.values() {
            profile.validate()?;
            if strict_legacy && profile.authentication.is_none() {
                if let (Some(secret), Some(public)) = (&profile.private_key, &profile.public_key) {
                    if secret.public_key() != *public {
                        return Err(invalid(
                            "legacy profile's private key does not match its public key",
                        ));
                    }
                }
                if profile.private_key.is_some() && profile.derivation_path.is_some() {
                    return Err(invalid(
                        "legacy profile has both a local key and Ledger derivation path",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn warn_if_legacy_changed(folder: &Path, origin: &LegacySnapshot) {
    let matches = legacy_file(folder).ok().flatten() == Some(origin.file)
        && read(&folder.join(origin.file.name()), true)
            .map(|bytes| HashValue::sha3_256_of(&bytes) == origin.sha3_256)
            .unwrap_or(false);
    if !matches {
        eprintln!("Warning: legacy config changed after profile upgrade. profiles-v2.yaml is authoritative; legacy edits have not been imported.");
    }
}

pub(crate) fn load(folder: &Path) -> CliTypedResult<CliConfig> {
    let (mut config, format, digest) = if present(&folder.join(V2_FILE))? {
        let path = folder.join(V2_FILE);
        let bytes = read(&path, false)?;
        let wire: VersionedConfig = decode(&path, &bytes)?;
        if wire.schema_version != VERSION {
            return Err(invalid(
                "unsupported profile schema version; use a compatible CLI",
            ));
        }
        if let Some(origin) = &wire.legacy_snapshot {
            warn_if_legacy_changed(folder, origin);
        } else if legacy_file(folder)?.is_some() {
            eprintln!("Warning: legacy config appeared after profile upgrade. profiles-v2.yaml is authoritative; legacy edits have not been imported.");
        }
        (
            CliConfig {
                profiles: wire.profiles,
                storage: None,
            },
            Format::V2 {
                legacy_snapshot: wire.legacy_snapshot,
            },
            HashValue::sha3_256_of(&bytes),
        )
    } else if v2_activated(folder)? {
        return Err(invalid("profiles-v2.yaml is missing after upgrade; restore the v2 store, do not fall back to legacy"));
    } else if let Some(file) = legacy_file(folder)? {
        let path = folder.join(file.name());
        let bytes = read(&path, true)?;
        let config = decode(&path, &bytes)?;
        (config, Format::Legacy(file), HashValue::sha3_256_of(&bytes))
    } else {
        return Err(CliError::ConfigNotFoundError(
            folder.join(LEGACY_YAML).display().to_string(),
        ));
    };
    validate(&config, matches!(format, Format::V2 { .. }))?;
    config.storage = Some(StorageSnapshot {
        folder: folder.to_path_buf(),
        format,
        digest,
    });
    Ok(config)
}

fn encode_v2(config: &CliConfig, origin: &Option<LegacySnapshot>) -> CliTypedResult<Vec<u8>> {
    serde_yaml::to_string(&VersionedConfigRef {
        schema_version: VERSION,
        profiles: &config.profiles,
        legacy_snapshot: origin,
    })
    .map(String::into_bytes)
    .map_err(|_| invalid("unable to serialize profile store"))
}

/// The released v1 CLI understands only classic Ed25519 keys, including
/// watch-only and Ledger profiles. A newer local PQ key is also a v2-only
/// feature even if it uses the legacy-shaped fields of the account model.
fn requires_v2(config: &CliConfig) -> bool {
    config.profiles.as_ref().is_some_and(|profiles| {
        profiles.values().any(|profile| {
            profile.authentication.is_some()
                || !profile.signers.is_empty()
                || profile
                    .public_key
                    .as_ref()
                    .is_some_and(|key| !matches!(key, AccountPublicKey::Ed25519(_)))
                || profile
                    .private_key
                    .as_ref()
                    .is_some_and(|key| !matches!(key, AccountPrivateKey::Ed25519(_)))
        })
    })
}

fn encode_legacy(config: &CliConfig) -> CliTypedResult<Vec<u8>> {
    if requires_v2(config) {
        return Err(invalid(
            "this authentication cannot be stored in a legacy profile file",
        ));
    }
    // The old CLI requires the public_key and account fields even when null;
    // v2 can omit them. Keep the actual legacy wire contract on legacy writes.
    let mut wire =
        serde_yaml::to_value(config).map_err(|_| invalid("unable to serialize profile store"))?;
    if let Some(profiles) = wire
        .get_mut("profiles")
        .and_then(serde_yaml::Value::as_mapping_mut)
    {
        for (_, profile) in profiles.iter_mut() {
            if let Some(profile) = profile.as_mapping_mut() {
                for field in ["public_key", "account"] {
                    let key = serde_yaml::Value::String(field.into());
                    if !profile.contains_key(&key) {
                        profile.insert(key, serde_yaml::Value::Null);
                    }
                }
            }
        }
    }
    serde_yaml::to_string(&wire)
        .map(String::into_bytes)
        .map_err(|_| invalid("unable to serialize profile store"))
}

/// Serialize new CLI writers. The old CLI does not take this lock, so v2 is
/// isolated; a legacy writer racing a legacy save remains unsupported.
fn lock(folder: &Path) -> CliTypedResult<File> {
    fs::create_dir_all(folder).map_err(|e| io_error(folder, e))?;
    let path = folder.join(LOCK_FILE);
    if present(&path)?
        && !fs::symlink_metadata(&path)
            .map_err(|e| io_error(&path, e))?
            .is_file()
    {
        return Err(invalid("profile lock must be a regular file"));
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&path).map_err(|e| io_error(&path, e))?;
    file.lock().map_err(|e| io_error(&path, e))?;
    ensure_ignored(folder)?;
    Ok(file)
}

fn ensure_ignored(folder: &Path) -> CliTypedResult<()> {
    let path = folder.join(GIT_IGNORE);
    if !present(&path)? {
        return atomic_write(&path, APTOS_FOLDER_GIT_IGNORE.as_bytes(), true, false);
    }
    let mut bytes = read(&path, false)?;
    // The default wildcard ignores everything. For custom .gitignore files,
    // append explicit rules last so earlier negations cannot expose credentials.
    if bytes == APTOS_FOLDER_GIT_IGNORE.as_bytes() || bytes.ends_with(IGNORE_RULES.as_bytes()) {
        return Ok(());
    }
    bytes.extend_from_slice(IGNORE_RULES.as_bytes());
    atomic_write(&path, &bytes, false, false)
}

fn mark_v2_active(folder: &Path) -> CliTypedResult<()> {
    let path = folder.join(ACTIVE_MARKER_FILE);
    if present(&path)? {
        return Ok(());
    }
    atomic_write(&path, b"2\n", true, false)
}

fn atomic_write(
    path: &Path,
    bytes: &[u8],
    create_new: bool,
    allow_symlink: bool,
) -> CliTypedResult<()> {
    atomic_write_with(path, create_new, allow_symlink, |file| {
        file.write_all(bytes)
    })
}

fn atomic_write_with(
    path: &Path,
    create_new: bool,
    allow_symlink: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> CliTypedResult<()> {
    // Preserve an existing legacy symlink without silently replacing the link.
    // V2 is never read from or written through a symlink.
    let target = if present(path)? {
        let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
        if metadata.file_type().is_symlink() && allow_symlink {
            let resolved = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
            if !fs::metadata(&resolved)
                .map_err(|e| io_error(&resolved, e))?
                .is_file()
            {
                return Err(invalid("profile store must point to a regular file"));
            }
            resolved
        } else if metadata.is_file() {
            path.to_path_buf()
        } else {
            return Err(invalid("profile store must be a regular file"));
        }
    } else {
        path.to_path_buf()
    };
    let parent = target
        .parent()
        .ok_or_else(|| invalid("profile store has no parent directory"))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(|e| io_error(&target, e))?;
    write(staged.as_file_mut()).map_err(|e| io_error(&target, e))?;
    staged
        .as_file()
        .sync_all()
        .map_err(|e| io_error(&target, e))?;
    if create_new {
        staged
            .persist_noclobber(&target)
            .map_err(|e| io_error(&target, e.error))?;
    } else {
        staged
            .persist(&target)
            .map_err(|e| io_error(&target, e.error))?;
    }
    #[cfg(unix)]
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|e| io_error(parent, e))?;
    Ok(())
}

fn check_snapshot(folder: &Path, snapshot: &StorageSnapshot) -> CliTypedResult<()> {
    let current = load(folder)?
        .storage
        .expect("loaded config has a storage snapshot");
    if current.format != snapshot.format
        || current.digest != snapshot.digest
        || current.folder != snapshot.folder
    {
        return Err(invalid(
            "profile store changed since it was loaded; reload and retry",
        ));
    }
    Ok(())
}

pub(crate) fn save(config: &CliConfig, folder: &Path) -> CliTypedResult<()> {
    let _lock = lock(folder)?;
    match &config.storage {
        Some(snapshot) => {
            check_snapshot(folder, snapshot)?;
            match &snapshot.format {
                Format::Legacy(file) if requires_v2(config) => {
                    // Selecting an authentication unsupported by the legacy CLI
                    // is an explicit opt-in to new capabilities. Publish v2
                    // instead of failing after an otherwise valid init/rotate.
                    validate(config, true)?;
                    let origin = Some(LegacySnapshot {
                        file: *file,
                        sha3_256: snapshot.digest,
                    });
                    let bytes = encode_v2(config, &origin)?;
                    check_snapshot(folder, snapshot)?;
                    atomic_write(&folder.join(V2_FILE), &bytes, true, false)?;
                    mark_v2_active(folder)?;
                    eprintln!("Profile uses new authentication. Saved to profiles-v2.yaml; the legacy file is unchanged.");
                    Ok(())
                },
                Format::Legacy(file) => {
                    validate(config, false)?;
                    atomic_write(
                        &folder.join(file.name()),
                        &encode_legacy(config)?,
                        false,
                        true,
                    )
                },
                Format::V2 { legacy_snapshot } => {
                    validate(config, true)?;
                    atomic_write(
                        &folder.join(V2_FILE),
                        &encode_v2(config, legacy_snapshot)?,
                        false,
                        false,
                    )?;
                    mark_v2_active(folder)
                },
            }
        },
        None => {
            if exists(folder)? {
                return Err(invalid(
                    "profile store already exists; load it before saving",
                ));
            }
            if requires_v2(config) {
                validate(config, true)?;
                atomic_write(
                    &folder.join(V2_FILE),
                    &encode_v2(config, &None)?,
                    true,
                    false,
                )?;
                mark_v2_active(folder)?;
                eprintln!("Profile uses new authentication. Saved to profiles-v2.yaml.");
                Ok(())
            } else {
                validate(config, false)?;
                atomic_write(
                    &folder.join(LEGACY_YAML),
                    &encode_legacy(config)?,
                    true,
                    true,
                )
            }
        },
    }
}

/// Only one atomic new-file publication. No legacy file is rewritten, moved or
/// deleted, and no transaction is signed or submitted. Legacy entries retain their
/// fields so existing regular CLI commands keep working after storage conversion.
pub(crate) fn upgrade(folder: &Path) -> CliTypedResult<bool> {
    let _lock = lock(folder)?;
    let config = load(folder)?;
    let snapshot = config
        .storage
        .as_ref()
        .expect("loaded config has a storage snapshot");
    match &snapshot.format {
        Format::V2 { .. } => {
            mark_v2_active(folder)?;
            Ok(false)
        },
        Format::Legacy(file) => {
            validate(&config, true)?;
            let origin = Some(LegacySnapshot {
                file: *file,
                sha3_256: snapshot.digest,
            });
            let bytes = encode_v2(&config, &origin)?;
            // Re-read the legacy snapshot immediately before publication.
            check_snapshot(folder, snapshot)?;
            atomic_write(&folder.join(V2_FILE), &bytes, true, false)?;
            mark_v2_active(folder)?;
            Ok(true)
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileAuthentication;

    const LEGACY: &str = r#"profiles:
  default:
    network: Testnet
    account: "0x1234"
    rest_url: "https://example.invalid/v1"
    private_key: "ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
    public_key: "ed25519-pub-0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
  ledger:
    account: "0x5"
    public_key: "ed25519-pub-0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    derivation_path: "m/44'/637'/0'/0'/0'"
  watch:
    account: "0x6"
    public_key: null
  incomplete:
    account: null
    public_key: null
"#;

    fn setup(file: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), LEGACY).unwrap();
        dir
    }

    fn rename(config: &mut CliConfig, from: &str, to: &str) {
        let profiles = config.profiles.as_mut().unwrap();
        let profile = profiles.remove(from).unwrap();
        profiles.insert(to.into(), profile);
    }

    fn explicit_hybrid() -> ProfileConfig {
        let sample: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        sample.profiles.unwrap().remove("petra_hybrid").unwrap()
    }

    #[test]
    fn storage_upgrade_preserves_every_profile_and_legacy_bytes() {
        for file in [LEGACY_YAML, LEGACY_YML] {
            let dir = setup(file);
            let folder = dir.path();
            let before = load(folder).unwrap();
            assert!(matches!(
                before.profiles.as_ref().unwrap()["default"]
                    .resolved_authentication()
                    .unwrap(),
                Some(ProfileAuthentication::Ed25519 { .. })
            ));
            let before = serde_yaml::to_value(&before).unwrap();
            assert!(upgrade(folder).unwrap());
            assert_eq!(fs::read(folder.join(file)).unwrap(), LEGACY.as_bytes());
            let upgraded = load(folder).unwrap();
            assert_eq!(serde_yaml::to_value(&upgraded).unwrap(), before);
            assert!(matches!(
                upgraded.storage.unwrap().format,
                Format::V2 { .. }
            ));
            let v2 = fs::read(folder.join(V2_FILE)).unwrap();
            assert_eq!(
                serde_yaml::from_slice::<VersionedConfig>(&v2)
                    .unwrap()
                    .schema_version,
                2
            );
            assert!(!upgrade(folder).unwrap());
            assert_eq!(fs::read(folder.join(V2_FILE)).unwrap(), v2);
            assert!(folder.join(ACTIVE_MARKER_FILE).is_file());
        }
    }

    #[test]
    fn legacy_reads_and_writes_stay_legacy_and_keep_null_fields() {
        let dir = setup(LEGACY_YML);
        let folder = dir.path();
        let mut config = load(folder).unwrap();
        rename(&mut config, "default", "renamed");
        save(&config, folder).unwrap();
        assert!(!folder.join(V2_FILE).exists());
        assert!(!folder.join(LEGACY_YAML).exists());
        let bytes = fs::read(folder.join(LEGACY_YML)).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_slice(&bytes).unwrap();
        let watch = value["profiles"]["watch"].as_mapping().unwrap();
        assert!(watch.contains_key(&serde_yaml::Value::String("public_key".into())));
        let incomplete = value["profiles"]["incomplete"].as_mapping().unwrap();
        assert!(incomplete.contains_key(&serde_yaml::Value::String("account".into())));
        assert!(load(folder)
            .unwrap()
            .profiles
            .unwrap()
            .contains_key("renamed"));
    }

    #[test]
    fn explicit_profiles_activate_v2_and_do_not_touch_legacy() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        let mut config = load(folder).unwrap();
        config
            .profiles
            .as_mut()
            .unwrap()
            .insert("hybrid".into(), explicit_hybrid());
        save(&config, folder).unwrap();
        assert_eq!(
            fs::read(folder.join(LEGACY_YAML)).unwrap(),
            LEGACY.as_bytes()
        );
        let loaded = load(folder).unwrap();
        assert!(loaded.profiles.unwrap()["hybrid"].authentication.is_some());
        assert!(!upgrade(folder).unwrap());
    }

    #[test]
    fn standalone_pq_keys_never_poison_legacy_even_on_fresh_init() {
        use crate::AccountPrivateKey;
        let mut generator = aptos_keygen::KeyGen::from_seed([37; 32]);
        let pq =
            AccountPrivateKey::SlhDsaSha2_128s(generator.generate_slh_dsa_sha2_128s_private_key());
        let pk = pq.public_key();
        let mut config = CliConfig::default();
        config.profiles.as_mut().unwrap().insert(
            "pq".into(),
            ProfileConfig {
                account: Some(pk.account_address()),
                public_key: Some(pk),
                private_key: Some(pq),
                ..ProfileConfig::default()
            },
        );
        let fresh = tempfile::tempdir().unwrap();
        save(&config, fresh.path()).unwrap();
        assert!(fresh.path().join(V2_FILE).is_file());
        assert!(!fresh.path().join(LEGACY_YAML).exists());
        let existing = setup(LEGACY_YAML);
        let mut active = load(existing.path()).unwrap();
        active
            .profiles
            .as_mut()
            .unwrap()
            .append(config.profiles.as_mut().unwrap());
        save(&active, existing.path()).unwrap();
        assert_eq!(
            fs::read(existing.path().join(LEGACY_YAML)).unwrap(),
            LEGACY.as_bytes()
        );
        assert!(load(existing.path())
            .unwrap()
            .profiles
            .unwrap()
            .contains_key("pq"));
    }

    #[test]
    fn stale_snapshots_and_default_writers_cannot_overwrite_newer_data() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        let mut old = load(folder).unwrap();
        upgrade(folder).unwrap();
        rename(&mut old, "default", "stale");
        assert!(save(&old, folder).is_err());
        let mut a = load(folder).unwrap();
        let mut b = load(folder).unwrap();
        rename(&mut a, "default", "first");
        save(&a, folder).unwrap();
        rename(&mut b, "default", "second");
        assert!(save(&b, folder).is_err());
        assert!(save(&CliConfig::default(), folder).is_err());
        let saved = load(folder).unwrap().profiles.unwrap();
        assert!(saved.contains_key("first"));
        assert!(!saved.contains_key("second"));
        assert!(!saved.contains_key("stale"));
    }

    #[test]
    fn malformed_unsupported_and_missing_active_v2_never_fall_back() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        upgrade(folder).unwrap();
        for malformed in [
            "schema_version: 99\nprofiles: {}\n",
            "schema_version: 2\nprofiles: [\n",
            "schema_version: 2\nprofiles: {}\nunknown_field: x\n",
            "schema_version: 2\nprofiles:\n  a: {account: '0x1'}\n  a: {account: '0x2'}\n",
        ] {
            fs::write(folder.join(V2_FILE), malformed).unwrap();
            assert!(load(folder).is_err());
            assert!(upgrade(folder).is_err());
        }
        fs::remove_file(folder.join(V2_FILE)).unwrap();
        assert!(exists(folder).unwrap());
        assert!(load(folder).is_err());
        assert!(upgrade(folder).is_err());
        assert!(save(&CliConfig::default(), folder).is_err());
        assert_eq!(
            fs::read(folder.join(LEGACY_YAML)).unwrap(),
            LEGACY.as_bytes()
        );
    }

    #[test]
    fn ambiguous_or_unknown_legacy_fields_are_not_silently_erased() {
        for yaml in [
            "profiles:\n  a: {account: '0x1', public_key: null}\n  a: {account: '0x2', public_key: null}\n",
            "profiles:\n  a: {account: '0x1', public_key: null, unknown_field: secret}\n",
            "profiles: {}\nunknown_root: secret\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(LEGACY_YAML);
            fs::write(&path, yaml).unwrap();
            assert!(upgrade(dir.path()).is_err());
            assert!(!dir.path().join(V2_FILE).exists());
            assert_eq!(fs::read(&path).unwrap(), yaml.as_bytes());
        }
    }

    #[test]
    fn mismatched_legacy_key_and_ledger_conflicts_fail_conversion_without_changes() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        let mismatched = LEGACY.replace(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        );
        fs::write(folder.join(LEGACY_YAML), &mismatched).unwrap();
        assert!(load(folder).is_ok());
        assert!(upgrade(folder).is_err());
        assert_eq!(
            fs::read(folder.join(LEGACY_YAML)).unwrap(),
            mismatched.as_bytes()
        );
        assert!(!folder.join(V2_FILE).exists());
    }

    #[test]
    fn atomic_write_failure_and_noclobber_preserve_exact_old_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(V2_FILE);
        fs::write(&path, b"original complete bytes").unwrap();
        let err = atomic_write_with(&path, false, false, |file| {
            file.write_all(b"partially written")?;
            Err(io::Error::other("injected write failure"))
        });
        assert!(err.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original complete bytes");
        assert!(atomic_write(&path, b"unexpected replacement", true, false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original complete bytes");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn concurrent_upgrades_only_publish_once() {
        let dir = setup(LEGACY_YAML);
        let path1 = dir.path().to_path_buf();
        let path2 = path1.clone();
        let one = std::thread::spawn(move || upgrade(&path1).unwrap());
        let two = std::thread::spawn(move || upgrade(&path2).unwrap());
        assert_ne!(one.join().unwrap(), two.join().unwrap());
        assert!(load(dir.path()).is_ok());
        assert_eq!(
            fs::read(dir.path().join(LEGACY_YAML)).unwrap(),
            LEGACY.as_bytes()
        );
    }

    #[cfg(unix)]
    #[test]
    fn credentials_owner_only_symlink_preserved_and_custom_gitignore_safe() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let target = folder.join("linked-config");
        fs::write(&target, LEGACY).unwrap();
        symlink(&target, folder.join(LEGACY_YAML)).unwrap();
        fs::write(folder.join(GIT_IGNORE), "!*\nother-file\n").unwrap();
        let mut config = load(folder).unwrap();
        rename(&mut config, "default", "renamed");
        save(&config, folder).unwrap();
        assert!(fs::symlink_metadata(folder.join(LEGACY_YAML))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(upgrade(folder).unwrap());
        assert_eq!(
            fs::metadata(folder.join(V2_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let ignores = fs::read_to_string(folder.join(GIT_IGNORE)).unwrap();
        assert!(ignores.starts_with("!*\nother-file\n"));
        assert!(ignores.ends_with(IGNORE_RULES));
        for credential in [
            LEGACY_YAML,
            LEGACY_YML,
            V2_FILE,
            ACTIVE_MARKER_FILE,
            LOCK_FILE,
        ] {
            assert!(ignores.lines().any(|line| line == format!("/{credential}")));
        }
        fs::remove_file(folder.join(V2_FILE)).unwrap();
        symlink(&target, folder.join(V2_FILE)).unwrap();
        assert!(load(folder).is_err());
    }

    /// Opt-in regression against the actual released CLI, not a stand-in.
    #[cfg(unix)]
    #[test]
    #[ignore = "requires APTOS_TEST_LEGACY_CLI pointing to Aptos CLI 9.7.0"]
    fn official_old_cli_renaming_does_not_touch_active_v2() {
        use std::process::Command;
        let executable = std::env::var("APTOS_TEST_LEGACY_CLI").unwrap();
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let work = root.path().join("work");
        let folder = work.join(".aptos");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(LEGACY_YAML), LEGACY).unwrap();
        // Verify newly written legacy null fields are accepted by the old CLI.
        let config = load(&folder).unwrap();
        save(&config, &folder).unwrap();
        let cli = |args: &[&str]| {
            let result = Command::new(&executable)
                .args(args)
                .current_dir(&work)
                .env("HOME", &home)
                .env("USERPROFILE", &home)
                .env("APTOS_DISABLE_TELEMETRY", "1")
                .env("APTOS_DISABLE_UPDATE_CHECK", "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "old CLI failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap()
        };
        assert!(cli(&["--version"]).contains("9.7.0"));
        assert!(cli(&["config", "show-profiles"]).contains("watch"));
        assert!(upgrade(&folder).unwrap());
        let mut config = load(&folder).unwrap();
        config
            .profiles
            .as_mut()
            .unwrap()
            .insert("hybrid".into(), explicit_hybrid());
        save(&config, &folder).unwrap();
        let v2 = fs::read(folder.join(V2_FILE)).unwrap();
        assert!(!cli(&["config", "show-profiles"]).contains("hybrid"));
        // Old CLI's writer drops null public keys on rewrite, so operate on a
        // known real Ed25519 profile. The v2 file remains completely independent.
        cli(&[
            "config",
            "rename-profile",
            "--profile",
            "default",
            "--new-profile-name",
            "old_rename",
        ]);
        assert_eq!(fs::read(folder.join(V2_FILE)).unwrap(), v2);
        let profiles = load(&folder).unwrap().profiles.unwrap();
        assert!(profiles.contains_key("default"));
        assert!(profiles.contains_key("hybrid"));
        assert!(!profiles.contains_key("old_rename"));
    }
    #[cfg(unix)]
    #[test]
    fn public_upgrade_command_respects_workspace_parent_and_global_config() {
        use std::process::Command;
        for global in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().join("home");
            let work = root.path().join("work");
            let child = work.join("a/b");
            let folder = if global {
                home.join(".aptos")
            } else {
                work.join(".aptos")
            };
            fs::create_dir_all(&folder).unwrap();
            fs::create_dir_all(&child).unwrap();
            fs::create_dir_all(&home).unwrap();
            if global {
                fs::write(
                    home.join(".aptos/global_config.yaml"),
                    "config_type: Global\n",
                )
                .unwrap();
            }
            fs::write(folder.join(LEGACY_YML), LEGACY).unwrap();
            let result = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "profile_store::tests::public_upgrade_command_child",
                    "--ignored",
                    "--nocapture",
                ])
                .current_dir(&child)
                .env("HOME", &home)
                .env("USERPROFILE", &home)
                .env("APTOS_UPGRADE_TEST_FOLDER", &folder)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(folder.join(V2_FILE).is_file());
            assert_eq!(
                fs::read(folder.join(LEGACY_YML)).unwrap(),
                LEGACY.as_bytes()
            );
            assert!(!child.join(".aptos").exists());
            assert!(load(&folder)
                .unwrap()
                .profiles
                .unwrap()
                .contains_key("renamed_from_child"));
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "subprocess helper; invoked by public_upgrade_command_respects_workspace_parent_and_global_config"]
    fn public_upgrade_command_child() {
        use crate::{ConfigSearchMode, UpgradeProfiles};
        use clap::Parser;
        let folder = PathBuf::from(std::env::var("APTOS_UPGRADE_TEST_FOLDER").unwrap());
        assert!(CliConfig::config_exists(
            ConfigSearchMode::CurrentDirAndParents
        ));
        let message = UpgradeProfiles::try_parse_from(["upgrade-profiles"])
            .unwrap()
            .run()
            .unwrap();
        assert!(message.contains("No account keys or addresses changed"));
        assert!(UpgradeProfiles::try_parse_from(["upgrade-profiles"])
            .unwrap()
            .run()
            .unwrap()
            .contains("already"));
        let mut config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents).unwrap();
        assert_eq!(config.storage.as_ref().unwrap().folder, folder);
        rename(&mut config, "default", "renamed_from_child");
        config.save().unwrap();
    }
}
