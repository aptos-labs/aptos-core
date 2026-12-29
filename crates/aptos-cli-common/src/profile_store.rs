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
    de::{self, DeserializeSeed, IgnoredAny, IntoDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const LEGACY_YAML: &str = "config.yaml";
const LEGACY_YML: &str = "config.yml";
const V2_FILE: &str = "profiles-v2.yaml";
const PREPARED_FILE: &str = ".profiles-v2-prepared.yaml";
const CLEANUP_FILE: &str = ".legacy-snapshot-cleanup";
const LOCK_FILE: &str = ".profiles.lock";
const VERSION: u32 = 2;
const ACTIVE_MARKER_FILE: &str = ".profiles-v2-active";
const IGNORE_RULES: &str = "\n# Aptos versioned profile credentials\n/profiles-v2.yaml\n/.profiles.lock\n/.profiles-v2-active\n/.profiles-v2-prepared.yaml\n/.legacy-snapshot-cleanup\n/.rotation-*.json\n/.rotation-*.lock\n/.tmp*\n/config.yaml\n/config.yml\n";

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
    // Keep only names, never the raw contents or parser errors (both may include secrets).
    invalid_entries: BTreeSet<String>,
    unknown_root: bool,
    unknown_profiles: BTreeSet<String>,
}

type RawProfiles = BTreeMap<String, IgnoredAny>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionedConfig {
    schema_version: u32,
    #[serde(default, deserialize_with = "unique_profiles")]
    profiles: Option<RawProfiles>,
    #[serde(default)]
    legacy_snapshot: Option<LegacySnapshot>,
}

// Legacy tools ignore unknown metadata. Retain that read contract but never
// reserialize a lossy typed projection back over the owner's file.
#[derive(Deserialize)]
struct LegacyConfig {
    #[serde(default, deserialize_with = "unique_profiles")]
    profiles: Option<RawProfiles>,
    #[serde(flatten)]
    extra: BTreeMap<String, IgnoredAny>,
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
    unique_profiles(deserializer)
}

fn unique_profiles<'de, D, T>(deserializer: D) -> Result<Option<BTreeMap<String, T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct UniqueProfiles<T>(BTreeMap<String, T>);
    impl<'de, T: Deserialize<'de>> Deserialize<'de> for UniqueProfiles<T> {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct UniqueVisitor<T>(std::marker::PhantomData<T>);
            impl<'de, T: Deserialize<'de>> Visitor<'de> for UniqueVisitor<T> {
                type Value = UniqueProfiles<T>;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a mapping of uniquely named profiles")
                }

                fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                    let mut profiles = BTreeMap::new();
                    while let Some((name, profile)) = map.next_entry::<String, T>()? {
                        if name.trim().is_empty() || name.chars().any(char::is_control) {
                            return Err(de::Error::custom("invalid profile name"));
                        }
                        if profiles.insert(name, profile).is_some() {
                            return Err(de::Error::custom("duplicate profile name"));
                        }
                    }
                    Ok(UniqueProfiles(profiles))
                }
            }
            deserializer.deserialize_map(UniqueVisitor(std::marker::PhantomData))
        }
    }
    Ok(Option::<UniqueProfiles<T>>::deserialize(deserializer)?.map(|profiles| profiles.0))
}

// Decode known fields from the original YAML stream, not from serde_yaml::Value.
// Value would turn a legal, unquoted address like 0x10 into the integer 16.
// Unknown legacy fields are accepted for reads only. Keep the v2 decoder strict.
struct ReadEntries<'a> {
    select: Option<&'a str>,
    legacy: bool,
}
type ReadResult = (BTreeMap<String, ProfileConfig>, BTreeSet<String>);

impl<'de> DeserializeSeed<'de> for ReadEntries<'_> {
    type Value = ReadResult;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct Envelope<'a>(ReadEntries<'a>);
        impl<'de> Visitor<'de> for Envelope<'_> {
            type Value = ReadResult;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a profile store")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut m: M) -> Result<Self::Value, M::Error> {
                let mut out = Default::default();
                while let Some(k) = m.next_key::<String>()? {
                    if k == "profiles" {
                        out = m.next_value_seed(Entries {
                            select: self.0.select,
                            legacy: self.0.legacy,
                        })?;
                    } else {
                        m.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_map(Envelope(self))
    }
}

struct Entries<'a> {
    select: Option<&'a str>,
    legacy: bool,
}
impl<'de> DeserializeSeed<'de> for Entries<'_> {
    type Value = ReadResult;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for Entries<'_> {
    type Value = ReadResult;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("named profiles")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut m: M) -> Result<Self::Value, M::Error> {
        let mut entries = BTreeMap::new();
        let mut unknown = BTreeSet::new();
        while let Some(name) = m.next_key::<String>()? {
            if self.select.is_some_and(|key| key != name) {
                m.next_value::<IgnoredAny>()?;
                continue;
            }
            let entry = if self.legacy {
                let (entry, extra) = m.next_value_seed(LegacyEntry)?;
                if extra {
                    unknown.insert(name.clone());
                }
                entry
            } else {
                m.next_value::<ProfileConfig>()?
            };
            entries.insert(name, entry);
        }
        Ok((entries, unknown))
    }
}

struct LegacyEntry;
impl<'de> DeserializeSeed<'de> for LegacyEntry {
    type Value = (ProfileConfig, bool);

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for LegacyEntry {
    type Value = (ProfileConfig, bool);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a legacy profile")
    }

    fn visit_map<M: MapAccess<'de>>(self, m: M) -> Result<Self::Value, M::Error> {
        struct Known<'a, M> {
            map: M,
            extra: &'a mut bool,
        }
        impl<'de, M: MapAccess<'de>> MapAccess<'de> for Known<'_, M> {
            type Error = M::Error;

            fn next_key_seed<K: DeserializeSeed<'de>>(
                &mut self,
                seed: K,
            ) -> Result<Option<K::Value>, Self::Error> {
                while let Some(key) = self.map.next_key::<String>()? {
                    match key.as_str() {
                        // Preserve the prototype's explicit-profile read
                        // contract in unversioned files. These two reserved
                        // fields are parsed and validated, NEVER ignored as
                        // extensions or downgraded to legacy authentication.
                        // requires_v2() keeps explicit keys out of new legacy writes.
                        "network" | "private_key" | "authentication" | "signers" | "public_key"
                        | "account" | "rest_url" | "faucet_url" | "derivation_path" => {
                            return seed.deserialize(key.into_deserializer()).map(Some)
                        },
                        _ => {
                            *self.extra = true;
                            self.map.next_value::<IgnoredAny>()?;
                        },
                    }
                }
                Ok(None)
            }

            fn next_value_seed<V: DeserializeSeed<'de>>(
                &mut self,
                seed: V,
            ) -> Result<V::Value, Self::Error> {
                self.map.next_value_seed(seed)
            }
        }
        let mut extra = false;
        let profile = ProfileConfig::deserialize(de::value::MapAccessDeserializer::new(Known {
            map: m,
            extra: &mut extra,
        }))?;
        Ok((profile, extra))
    }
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
    Ok(present(&folder.join(V2_FILE))?
        || v2_activated(folder)?
        || present(&folder.join(PREPARED_FILE))?
        || legacy_file(folder)?.is_some())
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

fn named_error(name: &str, problem: &str) -> CliError {
    invalid(&format!("profile {name:?}: {problem}"))
}

fn validate_entry(name: &str, profile: &ProfileConfig, strict_pairs: bool) -> CliTypedResult<()> {
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return Err(invalid(
            "profile name must not be empty or contain control characters",
        ));
    }
    profile
        .validate()
        .map_err(|e| named_error(name, &e.to_string()))?;
    if strict_pairs && profile.authentication.is_none() {
        if let (Some(secret), Some(public)) = (&profile.private_key, &profile.public_key) {
            if secret.public_key() != *public {
                return Err(named_error(
                    name,
                    "legacy private key does not match its public key",
                ));
            }
        }
        if profile.private_key.is_some() && profile.derivation_path.is_some() {
            return Err(named_error(
                name,
                "legacy profile has both a local key and Ledger derivation path",
            ));
        }
    }
    Ok(())
}

pub(crate) fn check_selected(config: &CliConfig, name: &str) -> CliTypedResult<()> {
    if config
        .storage
        .as_ref()
        .is_some_and(|s| s.invalid_entries.contains(name))
    {
        return Err(named_error(
            name,
            "invalid or unsupported profile schema; repair or delete this entry",
        ));
    }
    if let Some(profile) = config.profiles.as_ref().and_then(|p| p.get(name)) {
        validate_entry(name, profile, true)?;
    }
    Ok(())
}

pub(crate) fn contains(config: &CliConfig, name: &str) -> bool {
    config
        .profiles
        .as_ref()
        .is_some_and(|p| p.contains_key(name))
        || config
            .storage
            .as_ref()
            .is_some_and(|s| s.invalid_entries.contains(name))
}

fn validate(config: &CliConfig, strict_legacy: bool) -> CliTypedResult<()> {
    if let Some(storage) = &config.storage {
        if storage.unknown_root {
            return Err(invalid("legacy config has unrecognized top-level fields; read is supported, but preserve or remove those fields explicitly before writing"));
        }
        if let Some(name) = storage.unknown_profiles.first() {
            return Err(named_error(name, "unrecognized legacy fields; read is supported, but resolve those fields explicitly before writing"));
        }
        if let Some(name) = storage.invalid_entries.first() {
            return Err(named_error(
                name,
                "invalid entry would be lost on write; repair it or use config delete-profile",
            ));
        }
    }
    if let Some(profiles) = &config.profiles {
        for (name, profile) in profiles {
            validate_entry(name, profile, strict_legacy)?;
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
    let mut unknown_root = false;
    let (entries, format, bytes) = if present(&folder.join(V2_FILE))? {
        let path = folder.join(V2_FILE);
        let bytes = read(&path, false)?;
        // After publication but before the final directory sync, only the
        // exact envelope recorded by the pending marker can be selected.
        let marker_path = folder.join(ACTIVE_MARKER_FILE);
        if present(&marker_path)? {
            let marker = read(&marker_path, false)?;
            if marker != b"2\n" && marker != pending_marker(&bytes) {
                return Err(invalid("v2 activation marker does not match the published store; restore the matching v2 file before using a profile"));
            }
        }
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
            wire.profiles,
            Format::V2 {
                legacy_snapshot: wire.legacy_snapshot,
            },
            bytes,
        )
    } else if present(&folder.join(PREPARED_FILE))? {
        return Err(invalid(
            "interrupted v2 store publication; run aptos config upgrade-profiles to finish it",
        ));
    } else if v2_activated(folder)? {
        return Err(invalid("profiles-v2.yaml is missing after upgrade; restore the v2 store, do not fall back to legacy"));
    } else if let Some(file) = legacy_file(folder)? {
        let path = folder.join(file.name());
        let bytes = read(&path, true)?;
        let wire: LegacyConfig = decode(&path, &bytes)?;
        unknown_root = !wire.extra.is_empty();
        (wire.profiles, Format::Legacy(file), bytes)
    } else {
        return Err(CliError::ConfigNotFoundError(
            folder.join(LEGACY_YAML).display().to_string(),
        ));
    };
    let digest = HashValue::sha3_256_of(&bytes);
    let mut invalid_entries = BTreeSet::new();
    let mut unknown_profiles = BTreeSet::new();
    let profiles = entries.map(|names| {
        let read_entries = |select| {
            ReadEntries {
                select,
                legacy: matches!(format, Format::Legacy(_)),
            }
            .deserialize(serde_yaml::Deserializer::from_slice(&bytes))
        };
        // The normal case parses all profiles in a single pass. An unknown
        // signer or malformed key must not prevent recovery of healthy siblings.
        if let Ok((entries, extra)) = read_entries(None) {
            unknown_profiles = extra;
            return entries;
        }
        let mut entries = BTreeMap::new();
        for name in names.keys() {
            match read_entries(Some(name)) {
                Ok((mut one, mut extra)) => {
                    entries.append(&mut one);
                    unknown_profiles.append(&mut extra);
                },
                Err(_) => {
                    eprintln!(
                        "Warning: profile {name:?} could not be decoded; it remains on disk."
                    );
                    invalid_entries.insert(name.clone());
                },
            }
        }
        entries
    });
    if unknown_root || !unknown_profiles.is_empty() {
        eprintln!("Warning: unrecognized fields in legacy configuration; reads are supported, normal writes and upgrades are blocked to prevent data loss.");
    }
    Ok(CliConfig {
        profiles,
        storage: Some(StorageSnapshot {
            folder: folder.to_path_buf(),
            format,
            digest,
            invalid_entries,
            unknown_root,
            unknown_profiles,
        }),
    })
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

fn sync_dir(folder: &Path) -> CliTypedResult<()> {
    #[cfg(unix)]
    File::open(folder)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| io_error(folder, e))?;
    Ok(())
}

// Stage a complete owner-only envelope, then durably prevent legacy fallback
// BEFORE publishing it. On restart the staged file is never silently treated
// as the active configuration. upgrade-profiles can finish the interrupted save.
fn activate(folder: &Path, bytes: &[u8]) -> CliTypedResult<()> {
    if present(&folder.join(V2_FILE))?
        || v2_activated(folder)?
        || present(&folder.join(PREPARED_FILE))?
    {
        return Err(invalid(
            "profile activation state changed; reload before saving",
        ));
    }
    atomic_write(&folder.join(PREPARED_FILE), bytes, true, false)?;
    finish_activation(folder, |_| Ok(()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivationStep {
    MarkerSynced,
    Published,
}

// Caller holds the store lock. A rename within this directory consumes the
// staged credential file rather than leaving a second plaintext snapshot.
fn finish_activation(
    folder: &Path,
    checkpoint: impl Fn(ActivationStep) -> CliTypedResult<()>,
) -> CliTypedResult<()> {
    let staged = folder.join(PREPARED_FILE);
    let bytes = read(&staged, false)?;
    let wire: VersionedConfig = decode(&staged, &bytes)?;
    if wire.schema_version != VERSION || present(&folder.join(V2_FILE))? {
        return Err(invalid(
            "cannot reconcile staged v2 store with existing profile state",
        ));
    }
    // A crash may leave the staged file but no digest-bound marker.
    // Validate its full typed content before creating that marker, not
    // merely the untyped envelope. Never activate a malformed candidate.
    if wire.profiles.is_some() {
        let (entries, _) = ReadEntries {
            select: None,
            legacy: false,
        }
        .deserialize(serde_yaml::Deserializer::from_slice(&bytes))
        .map_err(|_| {
            invalid("staged v2 store contains an invalid profile; no activation performed")
        })?;
        for (name, profile) in entries {
            validate_entry(&name, &profile, true)?;
        }
    }
    match (&wire.legacy_snapshot, legacy_file(folder)?) {
        (Some(origin), Some(actual))
            if origin.file == actual
                && origin.sha3_256
                    == HashValue::sha3_256_of(&read(&folder.join(actual.name()), true)?) => {},
        (None, None) => {},
        _ => {
            return Err(invalid(
                "legacy state changed during v2 publication; staged profile was not activated",
            ))
        },
    }
    let marker = folder.join(ACTIVE_MARKER_FILE);
    let expected = pending_marker(&bytes);
    if present(&marker)? {
        if read(&marker, false)? != expected {
            return Err(invalid(
                "pending v2 store does not match activation marker; do not restore stale data",
            ));
        }
    } else {
        atomic_write(&marker, &expected, true, false)?;
    }
    sync_dir(folder)?;
    checkpoint(ActivationStep::MarkerSynced)?;
    fs::rename(&staged, folder.join(V2_FILE)).map_err(|e| io_error(&staged, e))?;
    checkpoint(ActivationStep::Published)?;
    sync_dir(folder)?;
    mark_v2_active(folder)
}

fn pending_marker(bytes: &[u8]) -> Vec<u8> {
    format!("pending-v2 {}\n", HashValue::sha3_256_of(bytes)).into_bytes()
}

fn mark_v2_active(folder: &Path) -> CliTypedResult<()> {
    let path = folder.join(ACTIVE_MARKER_FILE);
    if present(&path)? {
        let marker = read(&path, false)?;
        if marker == b"2\n" {
            return Ok(());
        }
        if marker != pending_marker(&read(&folder.join(V2_FILE), false)?) {
            return Err(invalid(
                "v2 activation marker does not match the published store",
            ));
        }
        sync_dir(folder)?;
        return atomic_write(&path, b"2\n", false, false);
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
    sync_dir(parent)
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

/// Test the actual proposed format and destination without publishing the new
/// account before a chain operation. Disk space/permissions can still change.
pub(crate) fn preflight(config: &CliConfig, folder: &Path) -> CliTypedResult<()> {
    let _lock = lock(folder)?;
    let snapshot = config
        .storage
        .as_ref()
        .ok_or_else(|| invalid("load the profile store before rotation"))?;
    check_snapshot(folder, snapshot)?;
    let (path, bytes, allow_symlink) = match &snapshot.format {
        Format::Legacy(file) if !requires_v2(config) => {
            validate(config, false)?;
            (folder.join(file.name()), encode_legacy(config)?, true)
        },
        Format::Legacy(file) => {
            validate(config, true)?;
            if present(&folder.join(PREPARED_FILE))? || v2_activated(folder)? {
                return Err(invalid(
                    "incomplete profile store activation; resolve it before rotating",
                ));
            }
            let origin = Some(LegacySnapshot {
                file: *file,
                sha3_256: snapshot.digest,
            });
            (folder.join(V2_FILE), encode_v2(config, &origin)?, false)
        },
        Format::V2 { legacy_snapshot } => {
            validate(config, true)?;
            mark_v2_active(folder)?;
            (
                folder.join(V2_FILE),
                encode_v2(config, legacy_snapshot)?,
                false,
            )
        },
    };
    let target = if allow_symlink {
        fs::canonicalize(&path).map_err(|e| io_error(&path, e))?
    } else {
        path
    };
    let parent = target
        .parent()
        .ok_or_else(|| invalid("profile store must have a parent"))?;
    let mut probe = tempfile::tempfile_in(parent).map_err(|e| io_error(parent, e))?;
    probe
        .write_all(&bytes)
        .and_then(|()| probe.sync_all())
        .map_err(|e| io_error(parent, e))?;
    sync_dir(parent)
}

pub(crate) fn confirm_save(config: &CliConfig, folder: &Path) -> CliTypedResult<()> {
    let _lock = lock(folder)?;
    let snapshot = config
        .storage
        .as_ref()
        .ok_or_else(|| invalid("no saved profile to confirm"))?;
    check_snapshot(folder, snapshot)?;
    match &snapshot.format {
        Format::V2 { .. } => mark_v2_active(folder)?,
        Format::Legacy(file) => {
            // A legacy symlink is written by renaming in the canonical
            // target's directory. Its fsync (not only .aptos/) must be
            // retried before a rotation recovery can discard its journal.
            let path = folder.join(file.name());
            let target = fs::canonicalize(&path).map_err(|e| io_error(&path, e))?;
            let parent = target
                .parent()
                .ok_or_else(|| invalid("profile store must have a parent"))?;
            sync_dir(parent)?;
        },
    }
    sync_dir(folder)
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
                    activate(folder, &bytes)?;
                    eprintln!("Profile uses new authentication. Saved to profiles-v2.yaml. The unchanged legacy snapshot may still contain plaintext private keys; use aptos config cleanup-legacy-snapshot when older CLIs are no longer needed.");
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
                    mark_v2_active(folder)?;
                    atomic_write(
                        &folder.join(V2_FILE),
                        &encode_v2(config, legacy_snapshot)?,
                        false,
                        false,
                    )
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
                activate(folder, &encode_v2(config, &None)?)?;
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

/// Remove only requested names. A structurally unrecognized entry is deletable
/// without loading any credentials from it. Never discard a different bad entry:
/// the caller may name more than one entry explicitly to repair such a store.
pub(crate) fn delete_profiles(folder: &Path, names: &[String]) -> CliTypedResult<String> {
    if names.is_empty() {
        return Err(invalid("provide at least one profile name"));
    }
    let mut config = load(folder)?;
    if let Some(name) = names.iter().find(|name| !contains(&config, name)) {
        return Err(named_error(name, "no such profile"));
    }
    let storage = config
        .storage
        .as_mut()
        .expect("loaded store has a snapshot");
    let legacy = matches!(storage.format, Format::V2 { .. })
        && (legacy_file(folder)?.is_some() || present(&folder.join(CLEANUP_FILE))?);
    for name in names {
        if let Some(profiles) = &mut config.profiles {
            profiles.remove(name);
        }
        storage.invalid_entries.remove(name);
        storage.unknown_profiles.remove(name);
    }
    save(&config, folder)?;
    let mut message = format!("Deleted profile {}", names.join(", "));
    if legacy {
        message.push_str(" from profiles-v2.yaml only. The old CLI snapshot (including any interrupted cleanup copy) may still contain its plaintext private key. To retire the entire old snapshot or resume interrupted cleanup, use aptos config cleanup-legacy-snapshot.");
    }
    Ok(message)
}

/// Explicitly retire the entire historical snapshot. Under the cooperating
/// writer lock, move it out of the old CLI's path, verify the moved bytes again
/// before deletion, and never follow a symlink. A new/edited file is never
/// unlinked; an interrupted cleanup can resume after verifying its digest.
pub(crate) fn cleanup_legacy_snapshot(folder: &Path) -> CliTypedResult<String> {
    let _lock = lock(folder)?;
    let config = load(folder)?;
    let snapshot = config
        .storage
        .as_ref()
        .expect("loaded store has a snapshot");
    let origin = match &snapshot.format {
        Format::V2 {
            legacy_snapshot: Some(origin),
        } => origin,
        Format::V2 {
            legacy_snapshot: None,
        } => return Err(invalid("no tracked legacy snapshot; no file removed")),
        Format::Legacy(_) => {
            return Err(invalid(
                "upgrade and verify the v2 store before retiring the legacy snapshot",
            ))
        },
    };
    // Do not delete anyone's only usable copy when the new store is broken.
    validate(&config, true)?;
    mark_v2_active(folder)?;
    sync_dir(folder)?;
    let final_path = folder.join(origin.file.name());
    let alternate = folder.join(match origin.file {
        LegacyFile::ConfigYaml => LEGACY_YML,
        LegacyFile::ConfigYml => LEGACY_YAML,
    });
    let held = folder.join(CLEANUP_FILE);
    if present(&alternate)? {
        return Err(invalid(
            "another legacy config file is present; no file removed",
        ));
    }
    if present(&held)? && present(&final_path)? {
        return Err(invalid(
            "both a legacy file and a cleanup copy exist; inspect them before continuing",
        ));
    }
    let verify = |path: &Path| -> CliTypedResult<()> {
        if HashValue::sha3_256_of(&read(path, false)?) != origin.sha3_256 {
            return Err(invalid(
                "legacy snapshot changed after upgrade; no data was deleted",
            ));
        }
        Ok(())
    };
    if present(&final_path)? {
        verify(&final_path)?;
        fs::rename(&final_path, &held).map_err(|e| io_error(&final_path, e))?;
        sync_dir(folder)?;
    }
    if present(&held)? {
        if let Err(err) = verify(&held) {
            // Do not clobber a concurrently recreated legacy path. If another
            // writer raced the rename, its bytes remain in the cleanup copy.
            return Err(invalid(&format!(
                "{err}; inspect {} before continuing",
                held.display()
            )));
        }
        if present(&final_path)? {
            return Err(invalid(
                "legacy file was recreated during cleanup; no staged bytes removed",
            ));
        }
        fs::remove_file(&held).map_err(|e| io_error(&held, e))?;
        sync_dir(folder)?;
    }
    // If the process stopped after unlink but before updating the v2 envelope,
    // both legacy paths are absent; it is safe to finish this step on retry.
    check_snapshot(folder, snapshot)?;
    atomic_write(
        &folder.join(V2_FILE),
        &encode_v2(&config, &None)?,
        false,
        false,
    )?;
    Ok("Retired the tracked legacy snapshot. Older CLI versions no longer have those profiles. Filesystem backups or other copies are not erased.".into())
}

/// Only one atomic new-file publication. No legacy file is rewritten, moved or
/// deleted, and no transaction is signed or submitted. Legacy entries retain their
/// fields so existing regular CLI commands keep working after storage conversion.
pub(crate) fn upgrade(folder: &Path) -> CliTypedResult<bool> {
    let _lock = lock(folder)?;
    if present(&folder.join(PREPARED_FILE))? {
        finish_activation(folder, |_| Ok(()))?;
        return Ok(true);
    }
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
            activate(folder, &bytes)?;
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
    fn legacy_prototype_fields_are_never_silently_downgraded() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        let path = folder.join(LEGACY_YAML);
        let mut config = load(folder).unwrap();
        config
            .profiles
            .as_mut()
            .unwrap()
            .insert("prototype".into(), explicit_hybrid());
        let original = serde_yaml::to_string(&config).unwrap();
        fs::write(&path, &original).unwrap();
        let mut loaded = load(folder).unwrap();
        let explicit = loaded.take_profile("prototype").unwrap().unwrap();
        assert!(explicit.authentication.is_some());
        assert!(explicit.private_key.is_none());

        // The old reader would ignore authentication, accepting an
        // otherwise usable legacy-shaped entry. This reader must not.
        let mut unsupported = original.clone();
        let index = unsupported.find("profiles:").unwrap() + "profiles:".len();
        unsupported.insert_str(
            index,
            "\n  unknown: {account: '0x10', authentication: {type: future_algorithm}}",
        );
        fs::write(&path, &unsupported).unwrap();
        let mut loaded = load(folder).unwrap();
        assert!(loaded.take_profile("default").unwrap().is_some());
        assert!(loaded.take_profile("unknown").is_err());
        assert!(upgrade(folder).is_err());
        assert_eq!(fs::read(&path).unwrap(), unsupported.as_bytes());
        assert!(!folder.join(V2_FILE).exists());

        fs::write(&path, &original).unwrap();
        assert!(upgrade(folder).unwrap());
        assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
        assert!(load(folder)
            .unwrap()
            .take_profile("prototype")
            .unwrap()
            .unwrap()
            .authentication
            .is_some());
    }

    #[test]
    fn standalone_pq_keys_never_poison_legacy_even_on_fresh_init() {
        use crate::AccountPrivateKey;
        let mut generator = aptos_keygen::KeyGen::from_seed([37; 32]);
        let pq =
            AccountPrivateKey::SlhDsaSha2_128s(generator.generate_slh_dsa_sha2_128s_private_key());
        let pk = pq.public_key();
        let mut config = CliConfig::default();
        config
            .profiles
            .as_mut()
            .unwrap()
            .insert("pq".into(), ProfileConfig {
                account: Some(pk.account_address()),
                public_key: Some(pk),
                private_key: Some(pq),
                ..ProfileConfig::default()
            });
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
    fn legacy_unknown_metadata_read_only_does_not_reinterpret_scalar_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LEGACY_YAML);
        // 0x10 is a string when decoding AccountAddress but a number for a
        // generic YAML value. Never canonicalize through that numeric Value.
        let original = "owner_extension: test-only\nprofiles:\n  good: {account: 0x10, public_key: null, future_field: sentinel}\n";
        fs::write(&path, original).unwrap();
        let mut config = load(dir.path()).unwrap();
        let profile = config.take_profile("good").unwrap().unwrap();
        assert_eq!(
            profile.account.unwrap(),
            aptos_types::account_address::AccountAddress::from_hex_literal("0x10").unwrap()
        );
        assert!(save(&config, dir.path()).is_err());
        assert!(upgrade(dir.path()).is_err());
        assert_eq!(fs::read(path).unwrap(), original.as_bytes());
    }

    #[test]
    fn unreadable_entries_and_invalid_bindings_do_not_poison_siblings() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        upgrade(folder).unwrap();
        let original = fs::read(folder.join(LEGACY_YAML)).unwrap();
        let mut doc: String = fs::read_to_string(folder.join(V2_FILE)).unwrap();
        let i = doc.find("profiles:").unwrap() + "profiles:".len();
        doc.insert_str(i,"\n  bad_key: { private_key: BAD_TEST_SECRET_MUST_NOT_BE_LOGGED }\n  bad_scheme: { authentication: { type: future_algorithm } }\n  bad_binding: { signers: [{public_key_index: 0, source: {type: external_signer, reference: example}}] }");
        fs::write(folder.join(V2_FILE), &doc).unwrap();
        let mut config = load(folder).unwrap();
        assert!(config.take_profile("default").unwrap().is_some());
        for name in ["bad_key", "bad_scheme", "bad_binding"] {
            assert!(config.contains_profile(name));
            let err = config.take_profile(name).unwrap_err().to_string();
            assert!(err.contains(name));
            assert!(!err.contains("BAD_TEST_SECRET"));
        }
        assert!(save(&config, folder).is_err());
        assert!(delete_profiles(folder, &["bad_key".into()]).is_err());
        assert_eq!(fs::read(folder.join(V2_FILE)).unwrap(), doc.as_bytes());
        assert!(delete_profiles(folder, &[
            "bad_key".into(),
            "bad_scheme".into(),
            "bad_binding".into()
        ])
        .unwrap()
        .contains("snapshot"));
        let mut recovered = load(folder).unwrap();
        assert!(recovered.take_profile("default").unwrap().is_some());
        assert!(!recovered.contains_profile("bad_key"));
        assert_eq!(fs::read(folder.join(LEGACY_YAML)).unwrap(), original);
    }

    #[test]
    fn preflight_checks_entire_upgrade_before_a_rotation_can_be_submitted() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        let mismatched = LEGACY.replace(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        );
        fs::write(folder.join(LEGACY_YAML), &mismatched).unwrap();
        let mut config = load(folder).unwrap();
        config
            .profiles
            .as_mut()
            .unwrap()
            .insert("new".into(), explicit_hybrid());
        assert!(config
            .preflight_save()
            .unwrap_err()
            .to_string()
            .contains("default"));
        assert!(!folder.join(V2_FILE).exists());
        assert!(!folder.join(PREPARED_FILE).exists());
        fs::write(folder.join(LEGACY_YAML), LEGACY).unwrap();
        let mut candidate = load(folder).unwrap();
        candidate
            .profiles
            .as_mut()
            .unwrap()
            .insert("new".into(), explicit_hybrid());
        candidate.preflight_save().unwrap();
        assert!(!folder.join(V2_FILE).exists());
        assert_eq!(
            fs::read(folder.join(LEGACY_YAML)).unwrap(),
            LEGACY.as_bytes()
        );
        // The proof of preflight is not a lease. A concurrent new name, even
        // after a successful preflight, must not be overwritten at commit.
        let mut competing = load(folder).unwrap();
        rename(&mut competing, "watch", "new");
        save(&competing, folder).unwrap();
        assert!(candidate.save().is_err());
        assert!(load(folder)
            .unwrap()
            .take_profile("new")
            .unwrap()
            .unwrap()
            .authentication
            .is_none());
    }

    #[test]
    fn malformed_stage_without_marker_is_not_activated() {
        for malformed in [
            "{authentication: {type: future_algorithm}}",
            "{signers: [{public_key_index: 0, source: {type: external_signer, reference: example}}]}",
        ] {
            let dir = setup(LEGACY_YML);
            let folder = dir.path();
            let config = load(folder).unwrap();
            let bytes = encode_v2(
                &config,
                &Some(LegacySnapshot {
                    file: LegacyFile::ConfigYml,
                    sha3_256: config.storage.as_ref().unwrap().digest,
                }),
            ).unwrap();
            let mut staged = String::from_utf8(bytes).unwrap();
            let index = staged.find("profiles:").unwrap() + "profiles:".len();
            staged.insert_str(index, &format!("\n  invalid: {malformed}"));
            atomic_write(&folder.join(PREPARED_FILE), staged.as_bytes(), true, false).unwrap();
            assert!(upgrade(folder).is_err());
            assert!(!folder.join(ACTIVE_MARKER_FILE).exists());
            assert!(!folder.join(V2_FILE).exists());
            assert!(load(folder).is_err());
            assert_eq!(fs::read(folder.join(PREPARED_FILE)).unwrap(), staged.as_bytes());
            assert_eq!(fs::read(folder.join(LEGACY_YML)).unwrap(), LEGACY.as_bytes());
        }
    }

    #[test]
    fn interrupted_activation_fails_closed_and_can_resume_without_changing_keys() {
        for failure in [ActivationStep::MarkerSynced, ActivationStep::Published] {
            let dir = setup(LEGACY_YML);
            let folder = dir.path();
            let config = load(folder).unwrap();
            let snap = config.storage.as_ref().unwrap();
            let bytes = encode_v2(
                &config,
                &Some(LegacySnapshot {
                    file: LegacyFile::ConfigYml,
                    sha3_256: snap.digest,
                }),
            )
            .unwrap();
            atomic_write(&folder.join(PREPARED_FILE), &bytes, true, false).unwrap();
            assert!(finish_activation(folder, |step| if step == failure {
                Err(invalid("injected storage failure"))
            } else {
                Ok(())
            })
            .is_err());
            assert!(folder.join(ACTIVE_MARKER_FILE).is_file());
            if failure == ActivationStep::MarkerSynced {
                assert!(load(folder).is_err()); // never use the old snapshot
                assert!(upgrade(folder).unwrap());
            } else {
                // An independently changed but still valid envelope cannot be
                // selected, nor can the legacy profile silently replace it.
                let path = folder.join(V2_FILE);
                let mut other = bytes.clone();
                other.extend_from_slice(b"\n# different store\n");
                fs::write(&path, &other).unwrap();
                assert!(load(folder).is_err());
                assert!(upgrade(folder).is_err());
                assert_eq!(fs::read(&path).unwrap(), other);
                fs::write(&path, &bytes).unwrap();
                // A save error after publication does NOT imply absence.
                load(folder).unwrap().confirm_save().unwrap();
            }
            assert_eq!(fs::read(folder.join(ACTIVE_MARKER_FILE)).unwrap(), b"2\n");
            assert_eq!(
                fs::read(folder.join(LEGACY_YML)).unwrap(),
                LEGACY.as_bytes()
            );
            assert_eq!(fs::read(folder.join(V2_FILE)).unwrap(), bytes);
            assert!(!folder.join(PREPARED_FILE).exists());
            fs::remove_file(folder.join(V2_FILE)).unwrap();
            assert!(load(folder).is_err());
        }
    }

    #[test]
    fn cleanup_is_explicit_and_never_deletes_changed_or_untracked_legacy_data() {
        let dir = setup(LEGACY_YAML);
        let folder = dir.path();
        upgrade(folder).unwrap();
        let msg = delete_profiles(folder, &["default".into()]).unwrap();
        assert!(msg.contains("plaintext private key"));
        assert_eq!(
            fs::read(folder.join(LEGACY_YAML)).unwrap(),
            LEGACY.as_bytes()
        );
        fs::write(folder.join(LEGACY_YAML), "# independently updated").unwrap();
        assert!(cleanup_legacy_snapshot(folder).is_err());
        assert_eq!(
            fs::read(folder.join(LEGACY_YAML)).unwrap(),
            b"# independently updated"
        );
        fs::write(folder.join(LEGACY_YAML), LEGACY).unwrap();
        fs::write(folder.join(LEGACY_YML), "independent alternate").unwrap();
        assert!(cleanup_legacy_snapshot(folder).is_err());
        fs::remove_file(folder.join(LEGACY_YML)).unwrap();
        // Simulate interruption just after moving the snapshot out of the path.
        fs::rename(folder.join(LEGACY_YAML), folder.join(CLEANUP_FILE)).unwrap();
        let message = delete_profiles(folder, &["ledger".into()]).unwrap();
        assert!(message.contains("plaintext private key"));
        assert!(message.contains("resume interrupted cleanup"));
        assert_eq!(
            fs::read(folder.join(CLEANUP_FILE)).unwrap(),
            LEGACY.as_bytes(),
        );
        assert!(!folder.join(LEGACY_YAML).exists());
        cleanup_legacy_snapshot(folder).unwrap();
        assert!(!folder.join(CLEANUP_FILE).exists());
        assert!(!folder.join(LEGACY_YAML).exists());
        let mut saved = load(folder).unwrap();
        assert!(!saved.contains_profile("default"));
        assert!(saved.take_profile("watch").unwrap().is_some());
        assert!(cleanup_legacy_snapshot(folder).is_err());
        fs::remove_file(folder.join(V2_FILE)).unwrap();
        assert!(load(folder).is_err());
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
        let store = dir.path().join("active");
        let folder = store.as_path();
        fs::create_dir(folder).unwrap();
        let target = dir.path().join("linked-config");
        fs::write(&target, LEGACY).unwrap();
        symlink(&target, folder.join(LEGACY_YAML)).unwrap();
        fs::write(folder.join(GIT_IGNORE), "!*\nother-file\n").unwrap();
        let mut config = load(folder).unwrap();
        rename(&mut config, "default", "renamed");
        save(&config, folder).unwrap();
        load(folder).unwrap().confirm_save().unwrap();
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
        assert_eq!(
            fs::canonicalize(&config.storage.as_ref().unwrap().folder).unwrap(),
            fs::canonicalize(folder).unwrap()
        );
        rename(&mut config, "default", "renamed_from_child");
        config.save().unwrap();
    }
}
