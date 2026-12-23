// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Offline provisioning. A single operator generates only its own private
//! keys. An independently authenticated roster pins all public submissions.
use super::{checkpoint::Entropy, registry, Author, HashValue};
use anyhow::{ensure, Context, Result};
use aptos_types::ml_dsa::{MlDsa65PrivateKey, MlDsa65PublicKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use slh_dsa::{signature::Keypair, Sha2_192s, SigningKey, VerifyingKey};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct Registration {
    epoch: u64,
    author: Author,
    checkpoint: Vec<u8>,
    message: MlDsa65PublicKey,
}

fn create(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(name))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// The root must be a pre-existing private directory. Never replace an
/// epoch directory, even if the previous attempt left partial output.
pub fn generate(root: &Path, author: Author, epoch: u64) -> Result<HashValue> {
    let meta = fs::symlink_metadata(root)?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "expected a private key directory"
    );
    ensure!(epoch > 0, "invalid epoch");
    let dir = root.join(epoch.to_string());
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let slh = SigningKey::<Sha2_192s>::new(&mut Entropy);
    let mut secret = slh.to_bytes();
    let result = create(&dir, "signing.key", secret.as_slice());
    secret.fill(0);
    result?;
    let mut seed = [0; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    let message = MlDsa65PrivateKey::from_seed(&seed);
    let result = create(&dir, "message.seed", &seed);
    seed.fill(0);
    result?;
    let public = bcs::to_bytes(&Registration {
        epoch,
        author,
        checkpoint: slh.verifying_key().to_bytes().to_vec(),
        message: message.public_key().clone(),
    })?;
    create(&dir, "registration.bcs", &public)?;
    fs::File::open(&dir)?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    Ok(HashValue::sha3_256_of(&public))
}

/// Each nonempty roster line is a validator address and SHA3-256 fingerprint.
/// Fingerprints must be authenticated independently of the submitted files.
pub fn assemble(
    roster: &Path,
    submissions: &[PathBuf],
    epoch: u64,
    interval: u64,
    output: &Path,
) -> Result<HashValue> {
    ensure!(epoch > 0 && interval > 0, "invalid epoch or interval");
    let mut members = BTreeMap::new();
    for line in fs::read_to_string(roster)?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let mut fields = line.split_whitespace();
        let author = fields
            .next()
            .context("missing validator")?
            .parse::<Author>()?;
        let hash =
            HashValue::from_slice(&hex::decode(fields.next().context("missing fingerprint")?)?)?;
        ensure!(
            fields.next().is_none() && members.insert(author, hash).is_none(),
            "malformed or duplicate roster entry"
        );
    }
    ensure!(
        !members.is_empty()
            && members.len() <= u16::MAX as usize
            && members.len() == submissions.len(),
        "incomplete committee"
    );
    let mut checkpoint = BTreeMap::new();
    let mut messages = BTreeMap::new();
    for file in submissions {
        let mut bytes = vec![];
        fs::File::open(file)?.take(4097).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 4096, "oversized registration");
        let record: Registration = bcs::from_bytes(&bytes)?;
        ensure!(
            record.epoch == epoch
                && members.remove(&record.author) == Some(HashValue::sha3_256_of(&bytes)),
            "unapproved, duplicate or wrong-epoch registration"
        );
        ensure!(
            VerifyingKey::<Sha2_192s>::try_from(record.checkpoint.as_slice()).is_ok(),
            "invalid checkpoint key"
        );
        checkpoint.insert(record.author, record.checkpoint);
        messages.insert(record.author, record.message);
    }
    ensure!(
        members.is_empty()
            && checkpoint.values().collect::<HashSet<_>>().len() == checkpoint.len()
            && messages.values().collect::<HashSet<_>>().len() == messages.len(),
        "incomplete or duplicate key registry"
    );
    let digest = registry::commitment(epoch, interval, &checkpoint, &messages)?;
    fs::create_dir(output)?;
    create(output, "validators.bcs", &bcs::to_bytes(&checkpoint)?)?;
    create(output, "message-validators.bcs", &bcs::to_bytes(&messages)?)?;
    fs::File::open(output)?.sync_all()?;
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simple_it::{auth::Auth, checkpoint::Keys};
    use aptos_types::{epoch_state::EpochState, validator_verifier::random_validator_verifier};

    #[test]
    fn independently_generated_keys_load_under_one_approved_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let (validators, verifier) = random_validator_verifier(2, None, true);
        let epoch = EpochState::new(7, verifier);
        let mut lines = String::new();
        let mut files = vec![];
        for (index, v) in validators.iter().enumerate() {
            let root = tmp.path().join(index.to_string());
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let author = v.author();
            let hash = generate(&root, author, 7).unwrap();
            assert!(generate(&root, author, 7).is_err());
            lines.push_str(&format!("{author} {}\n", hex::encode(hash.as_ref())));
            files.push(root.join("7/registration.bcs"));
        }
        let roster = tmp.path().join("roster");
        fs::write(&roster, &lines).unwrap();
        let output = tmp.path().join("public");
        assert!(assemble(&roster, &files[..1], 7, 32, &output).is_err());
        assert!(assemble(&roster, &files, 8, 32, &output).is_err());
        assert!(assemble(
            &roster,
            &[files[0].clone(), files[0].clone()],
            7,
            32,
            &output
        )
        .is_err());
        let digest = assemble(&roster, &files, 7, 32, &output).unwrap();
        assert!(assemble(&roster, &files, 7, 32, &output).is_err());
        files.reverse();
        assert_eq!(
            assemble(&roster, &files, 7, 32, &tmp.path().join("again")).unwrap(),
            digest
        );
        for (index, v) in validators.iter().enumerate() {
            let root = tmp.path().join(index.to_string());
            for file in ["validators.bcs", "message-validators.bcs"] {
                fs::copy(output.join(file), root.join("7").join(file)).unwrap();
            }
            let keys = Keys::load(Some(&root), v.author(), &epoch).unwrap();
            let auth = Auth::load(
                &root,
                v.author(),
                &epoch,
                HashValue::zero(),
                32,
                keys.registry.as_ref().unwrap(),
            )
            .unwrap();
            assert_eq!(auth.commitment, digest);
        }
    }
}
