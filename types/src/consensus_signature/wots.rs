// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Forge-only WOTS+C. The epoch validator BLS key certifies the SLH identity.
//! Every newly built window uses independent entropy, including after restart.
use super::RoundRole;
use aptos_crypto::{
    bls12381,
    hash::{CryptoHash, HashValue},
    slh_dsa_sha2_128s as slh,
    traits::signing_message,
    CryptoMaterialError, PrivateKey, Signature, SigningKey,
};
use aptos_crypto_derive::{BCSCryptoHash, CryptoHasher};
use dashmap::DashMap;
use ligerito_wots::{verify_one, Domain, WotsKeyPair, WotsPublicKey};
use once_cell::sync::Lazy;
use serde::{
    de::{self, Deserializer},
    ser::Serializer,
    Deserialize, Serialize,
};
use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex, OnceLock},
};

const ROUNDS: u64 = 100;
const ROLES: usize = 5;
const COUNT: usize = ROUNDS as usize * ROLES;
const SIGNATURE_LENGTH: usize = 32 + 2 + ligerito_wots::SIGNATURE_BYTES;
const SIGNATURE_NAME: &str = "WotsCSignature";
type Id = [u8; 32];

#[derive(Clone, Debug, Serialize, Deserialize, CryptoHasher, BCSCryptoHash)]
struct WotsIdentity {
    public: slh::PublicKey,
}

#[derive(Clone, Debug, Serialize, Deserialize, CryptoHasher, BCSCryptoHash)]
struct WotsWindow {
    owner: bls12381::PublicKey,
    epoch: u64,
    first: u64,
    nonce: [u8; 16],
    keys: Vec<[u8; 16]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    identity: WotsIdentity,
    certificate: bls12381::Signature,
    window: WotsWindow,
    signature: slh::Signature,
}

static VERIFIED: Lazy<DashMap<Id, Arc<Manifest>>> = Lazy::new(DashMap::new);
static MISSING: Lazy<DashMap<Id, ()>> = Lazy::new(DashMap::new);

impl Manifest {
    pub fn id(&self) -> Id {
        *self.window.hash()
    }

    pub fn owner(&self) -> &bls12381::PublicKey {
        &self.window.owner
    }

    pub fn epoch(&self) -> u64 {
        self.window.epoch
    }

    pub fn install(self, expected: &bls12381::PublicKey) -> anyhow::Result<Id> {
        anyhow::ensure!(
            self.owner() == expected && self.window.keys.len() == COUNT,
            "invalid WOTS manifest"
        );
        let id = self.id();
        if !VERIFIED.contains_key(&id) {
            self.certificate.verify(&self.identity, expected)?;
            self.signature.verify(&self.window, &self.identity.public)?;
            VERIFIED.insert(id, Arc::new(self));
        }
        MISSING.remove(&id);
        Ok(id)
    }
}

pub fn lookup(id: &Id) -> Option<Arc<Manifest>> {
    VERIFIED.get(id).map(|m| m.clone())
}
pub fn missing() -> Vec<Id> {
    MISSING.iter().map(|e| *e.key()).take(64).collect()
}

enum Slot {
    Fresh(WotsKeyPair),
    Used(Id, WotsSignature),
}

struct Batch {
    id: Id,
    slots: Mutex<Vec<Slot>>,
}

type WindowKey = (u64, u64);
struct State {
    identity: WotsIdentity,
    certificate: bls12381::Signature,
    secret: slh::PrivateKey,
    owner: bls12381::PublicKey,
    windows: DashMap<WindowKey, Arc<OnceLock<Batch>>>,
    auxiliary: Mutex<HashMap<Id, WotsSignature>>,
}

static SIGNERS: Lazy<DashMap<Vec<u8>, Arc<State>>> = Lazy::new(DashMap::new);

#[derive(Clone)]
pub struct WotsSigningKey(Arc<State>);

impl fmt::Debug for WotsSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("WotsSigningKey(<elided>)")
    }
}

impl WotsSigningKey {
    pub fn from_private(private: &bls12381::PrivateKey) -> Self {
        let owner = private.public_key();
        let state = SIGNERS.entry(owner.to_bytes().to_vec()).or_insert_with(|| {
            let mut seed = Vec::new();
            for counter in [0u8, 1] {
                let mut input = b"APTOS_FORGE_SLH_IDENTITY_V1".to_vec();
                input.push(counter);
                input.extend(private.to_bytes());
                seed.extend(HashValue::sha3_256_of(&input).as_ref());
            }
            let secret =
                slh::PrivateKey::try_from(&seed[..slh::PRIVATE_KEY_LENGTH]).expect("SLH seed");
            let identity = WotsIdentity {
                public: secret.public_key(),
            };
            let certificate = private.sign(&identity).expect("certify SLH identity");
            Arc::new(State {
                identity,
                certificate,
                secret,
                owner,
                windows: DashMap::new(),
                auxiliary: Mutex::new(HashMap::new()),
            })
        });
        Self(state.clone())
    }

    fn generate(&self, (epoch, first): WindowKey) -> Batch {
        let seed: Id = rand::random();
        let nonce = rand::random();
        let mut slots = Vec::with_capacity(COUNT);
        let mut keys = Vec::with_capacity(COUNT);
        for i in 0..COUNT {
            let pair = WotsKeyPair::derive(&seed, Domain::new(nonce, i as u64));
            keys.push(pair.pk.0);
            slots.push(Slot::Fresh(pair));
        }
        let window = WotsWindow {
            owner: self.0.owner.clone(),
            epoch,
            first,
            nonce,
            keys,
        };
        let manifest = Manifest {
            identity: self.0.identity.clone(),
            certificate: self.0.certificate.clone(),
            signature: self.0.secret.sign(&window).expect("sign WOTS window"),
            window,
        };
        let id = manifest.id();
        VERIFIED.insert(id, Arc::new(manifest));
        Batch {
            id,
            slots: Mutex::new(slots),
        }
    }

    fn window(&self, key: WindowKey) -> Arc<OnceLock<Batch>> {
        self.0.windows.entry(key).or_default().clone()
    }

    fn prefetch(&self, key: WindowKey) {
        if let dashmap::mapref::entry::Entry::Vacant(entry) = self.0.windows.entry(key) {
            let cell = entry.insert(Arc::new(OnceLock::new())).clone();
            let signer = self.clone();
            std::thread::spawn(move || {
                cell.get_or_init(|| signer.generate(key));
            });
        }
    }

    pub fn start_epoch(&self, epoch: u64) {
        self.prefetch((epoch, 1));
        self.prefetch((epoch, 1 + ROUNDS));
    }

    pub fn published(&self) -> Vec<Id> {
        self.0
            .windows
            .iter()
            .filter_map(|entry| entry.value().get().map(|batch| batch.id))
            .collect()
    }

    fn sign_slot(
        &self,
        key: WindowKey,
        index: usize,
        bytes: &[u8],
    ) -> Result<WotsSignature, CryptoMaterialError> {
        let cell = self.window(key);
        let batch = cell.get_or_init(|| self.generate(key));
        let digest = *HashValue::sha3_256_of(bytes);
        let mut slots = batch.slots.lock().expect("WOTS slots poisoned");
        match &slots[index] {
            Slot::Used(old, sig) if old == &digest => Ok(sig.clone()),
            Slot::Used(..) => Err(CryptoMaterialError::ValidationError),
            Slot::Fresh(pair) => {
                let mut wire = [0; SIGNATURE_LENGTH];
                wire[..32].copy_from_slice(&batch.id);
                wire[32..34].copy_from_slice(&(index as u16).to_le_bytes());
                wire[34..].copy_from_slice(&pair.sign(bytes).to_bytes());
                let signature = WotsSignature::from_array(wire);
                slots[index] = Slot::Used(digest, signature.clone());
                Ok(signature)
            },
        }
    }

    pub fn sign_round<T: Serialize + CryptoHash>(
        &self,
        epoch: u64,
        round: u64,
        role: RoundRole,
        message: &T,
    ) -> Result<WotsSignature, CryptoMaterialError> {
        if round == 0 {
            return self.sign(message);
        }
        let offset = (round - 1) % ROUNDS;
        let first = round - offset;
        if let Some(next) = first.checked_add(ROUNDS) {
            self.prefetch((epoch, next));
        }
        self.sign_slot(
            (epoch, first),
            offset as usize * ROLES + role as usize,
            &signing_message(message)?,
        )
    }

    // Separate pool for non-round statements, e.g. randomness and pipeline initialization.
    pub fn sign<T: Serialize + CryptoHash>(
        &self,
        message: &T,
    ) -> Result<WotsSignature, CryptoMaterialError> {
        let bytes = signing_message(message)?;
        let digest = *HashValue::sha3_256_of(&bytes);
        let mut pool = self.0.auxiliary.lock().expect("WOTS auxiliary poisoned");
        if let Some(sig) = pool.get(&digest) {
            return Ok(sig.clone());
        }
        let n = pool.len();
        let sig = self.sign_slot(((n / COUNT) as u64, 0), n % COUNT, &bytes)?;
        pool.insert(digest, sig.clone());
        Ok(sig)
    }
}

#[derive(Debug)]
pub struct WotsVerificationKey(bls12381::PublicKey);

impl WotsVerificationKey {
    pub fn derive(public: &bls12381::PublicKey) -> Self {
        Self(public.clone())
    }

    pub fn verify<T: Serialize + CryptoHash>(
        &self,
        message: &T,
        sig: &WotsSignature,
    ) -> Result<(), CryptoMaterialError> {
        self.verify_signing_message(&signing_message(message)?, sig)
    }

    pub fn verify_signing_message(
        &self,
        bytes: &[u8],
        sig: &WotsSignature,
    ) -> Result<(), CryptoMaterialError> {
        let id: Id = sig.0[..32].try_into().unwrap();
        let index = u16::from_le_bytes(sig.0[32..34].try_into().unwrap()) as usize;
        let Some(manifest) = lookup(&id) else {
            if MISSING.len() < 256 {
                MISSING.insert(id, ());
            }
            return Err(CryptoMaterialError::ValidationError);
        };
        if manifest.owner() != &self.0 || index >= COUNT {
            return Err(CryptoMaterialError::ValidationError);
        }
        let domain = Domain::new(manifest.window.nonce, index as u64);
        let proof = ligerito_wots::WotsSignature::from_bytes(sig.0[34..].try_into().unwrap());
        if verify_one(
            &WotsPublicKey(manifest.window.keys[index]),
            &domain,
            bytes,
            &proof,
        ) {
            Ok(())
        } else {
            Err(CryptoMaterialError::ValidationError)
        }
    }
}
/// The WOTS+C signature of one validator. A clone shares the signature bytes.
#[derive(Clone)]
pub struct WotsSignature(Arc<[u8; SIGNATURE_LENGTH]>);

impl WotsSignature {
    pub const LENGTH: usize = SIGNATURE_LENGTH;

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_vec()
    }

    fn from_array(bytes: [u8; Self::LENGTH]) -> Self {
        Self(Arc::new(bytes))
    }

    /// Mirrors `LazyBlsSignature::from_signature`. Wots needs no lazy form.
    pub fn from_signature(signature: &Self) -> Self {
        signature.clone()
    }

    /// Mirrors `LazyBlsSignature::decompress`. Wots needs no lazy form.
    pub fn decompress(&self) -> Result<Self, CryptoMaterialError> {
        Ok(self.clone())
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn dummy_signature() -> Self {
        Self::from_array([0u8; Self::LENGTH])
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn from_raw_bytes_for_test(bytes: [u8; Self::LENGTH]) -> Self {
        Self::from_array(bytes)
    }
}

impl TryFrom<&[u8]> for WotsSignature {
    type Error = CryptoMaterialError;

    fn try_from(bytes: &[u8]) -> Result<Self, CryptoMaterialError> {
        <[u8; Self::LENGTH]>::try_from(bytes)
            .map(Self::from_array)
            .map_err(|_| CryptoMaterialError::WrongLengthError)
    }
}

impl PartialEq for WotsSignature {
    fn eq(&self, other: &Self) -> bool {
        self.0[..] == other.0[..]
    }
}

impl Eq for WotsSignature {}

impl std::hash::Hash for WotsSignature {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0[..].hash(state);
    }
}

// Shows a short prefix only. A full signature is 306 bytes.
impl fmt::Display for WotsSignature {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "0x{}..", hex::encode(&self.0[..8]))
    }
}

impl fmt::Debug for WotsSignature {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "WotsSignature({})", self)
    }
}

impl Serialize for WotsSignature {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            serializer.serialize_str(&format!("0x{}", hex::encode(&self.0[..])))
        } else {
            serializer
                .serialize_newtype_struct(SIGNATURE_NAME, serde_bytes::Bytes::new(&self.0[..]))
        }
    }
}

impl<'de> Deserialize<'de> for WotsSignature {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        fn from_slice<E: de::Error>(bytes: &[u8]) -> Result<WotsSignature, E> {
            WotsSignature::try_from(bytes).map_err(|_| {
                E::custom(format!(
                    "invalid WOTS+C signature length: {} (expected {})",
                    bytes.len(),
                    WotsSignature::LENGTH
                ))
            })
        }

        if deserializer.is_human_readable() {
            let encoded = <String>::deserialize(deserializer)?;
            let stripped = encoded.strip_prefix("0x").unwrap_or(&encoded);
            from_slice(&hex::decode(stripped).map_err(de::Error::custom)?)
        } else {
            #[derive(Deserialize)]
            #[serde(rename = "WotsCSignature")]
            struct Value<'a>(&'a [u8]);

            from_slice(Value::deserialize(deserializer)?.0)
        }
    }
}

/// The signatures of a set of validators on a certificate, in ascending order of
/// validator index. This is the Wots replacement for a BLS aggregate signature.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WotsMultiSignature(Vec<WotsSignature>);

impl WotsMultiSignature {
    pub fn new(signatures: Vec<WotsSignature>) -> Self {
        Self(signatures)
    }

    pub fn signatures(&self) -> &[WotsSignature] {
        &self.0
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0
            .iter()
            .flat_map(|signature| signature.0.iter().copied())
            .collect()
    }

    /// Mirrors `LazyBlsSignature::from_signature`. Wots needs no lazy form.
    pub fn from_signature(signature: &Self) -> Self {
        signature.clone()
    }

    /// Mirrors `LazyBlsSignature::decompress`. Wots needs no lazy form.
    pub fn decompress(&self) -> Result<Self, CryptoMaterialError> {
        Ok(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_crypto::{test_utils::TestAptosCrypto, Uniform};

    #[test]
    fn wots_windows_and_recovery() {
        let private = bls12381::PrivateKey::generate(&mut rand::thread_rng());
        let public = private.public_key();
        let signer = WotsSigningKey::from_private(&private);
        let verifier = WotsVerificationKey::derive(&public);
        let msg = TestAptosCrypto("vote".into());
        let other = TestAptosCrypto("conflict".into());
        let vote = signer.sign_round(4, 100, RoundRole::Vote, &msg).unwrap();
        assert_eq!(
            vote,
            signer.sign_round(4, 100, RoundRole::Vote, &msg).unwrap()
        );
        assert!(signer.sign_round(4, 100, RoundRole::Vote, &other).is_err());
        assert!(verifier.verify(&other, &vote).is_err());
        let timeout = signer
            .sign_round(4, 100, RoundRole::Timeout, &other)
            .unwrap();
        verifier.verify(&other, &timeout).unwrap();
        let id: Id = vote.0[..32].try_into().unwrap();
        let (_, batch) = VERIFIED.remove(&id).unwrap();
        assert!(verifier.verify(&msg, &vote).is_err());
        assert!(missing().contains(&id));
        let bytes = bcs::to_bytes(batch.as_ref()).unwrap();
        let mut tampered: Manifest = bcs::from_bytes(&bytes).unwrap();
        tampered.window.keys.swap(0, 1);
        assert!(tampered.install(&public).is_err());
        let received: Manifest = bcs::from_bytes(&bytes).unwrap();
        assert_eq!(received.install(&public).unwrap(), id);
        verifier.verify(&msg, &vote).unwrap();
        assert!(!missing().contains(&id));
        for (epoch, round) in [(4, 101), (5, 100)] {
            let next = signer
                .sign_round(epoch, round, RoundRole::Vote, &msg)
                .unwrap();
            assert_ne!(&next.0[..32], &id);
            verifier.verify(&msg, &next).unwrap();
        }
    }
}
