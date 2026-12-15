// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#[cfg(feature = "pq-consensus-any")]
use crate::consensus_signature::{
    pq_verification_key, ConsensusMultiSignature, PqSignature, PqVerificationKey,
};
#[cfg(any(test, feature = "fuzzing"))]
use crate::validator_signer::ValidatorSigner;
use crate::{
    account_address::AccountAddress,
    aggregate_signature::AggregateSignature,
    consensus_signature::ConsensusSignature,
    ledger_info::{SignatureWithStatus, VoteSignature},
    on_chain_config::ValidatorSet,
};
use anyhow::{ensure, Result};
use aptos_bitvec::BitVec;
#[cfg(not(feature = "pq-consensus-any"))]
use aptos_crypto::bls12381;
#[cfg(feature = "pq-consensus-any")]
use aptos_crypto::traits::signing_message;
use aptos_crypto::{
    bls12381::{bls12381_keys, PublicKey},
    hash::CryptoHash,
};
#[cfg(any(not(feature = "pq-consensus-any"), feature = "pq-consensus-hybrid"))]
use aptos_crypto::{Signature, VerifyingKey};
use dashmap::DashSet;
use derivative::Derivative;
use itertools::Itertools;
#[cfg(any(test, feature = "fuzzing"))]
use proptest_derive::Arbitrary;
#[cfg(feature = "pq-consensus-any")]
use rayon::iter::IntoParallelRefIterator;
use rayon::iter::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};
use serde::{Deserialize, Deserializer, Serialize};
#[cfg(feature = "pq-consensus-any")]
use std::sync::{Arc, OnceLock};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};
use thiserror::Error;

#[cfg(feature = "pq-consensus-any")]
const PQ_MIN_SIGNATURES_PER_TASK: usize = 4;

/// A certificate has one ML-DSA signature per signer, and they verify in parallel.
/// A dedicated pool keeps this verification out of the queue of the global rayon pool,
/// which other components share.
#[cfg(feature = "pq-consensus-any")]
static PQ_VERIFICATION_POOL: once_cell::sync::Lazy<rayon::ThreadPool> =
    once_cell::sync::Lazy::new(|| {
        rayon::ThreadPoolBuilder::new()
            .thread_name(|index| format!("pq-sig-verify-{}", index))
            .build()
            .expect("failed to build the ML-DSA verification thread pool")
    });

/// Errors possible during signature verification.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("Author is unknown")]
    /// The author for this signature is unknown by this validator.
    UnknownAuthor,
    #[error(
        "The voting power ({}) is less than expected voting power ({})",
        voting_power,
        expected_voting_power
    )]
    TooLittleVotingPower {
        voting_power: u128,
        expected_voting_power: u128,
    },
    #[error("Signature is empty")]
    /// The signature is empty
    EmptySignature,
    #[error("Multi signature is invalid")]
    /// The multi signature is invalid
    InvalidMultiSignature,
    #[error("Aggregated signature is invalid")]
    /// The multi signature is invalid
    InvalidAggregatedSignature,
    #[error("Inconsistent Block Info")]
    InconsistentBlockInfo,
    #[error("Failed to aggregate public keys")]
    FailedToAggregatePubKey,
    #[error("Failed to aggregate signatures")]
    FailedToAggregateSignature,
    #[error("Failed to verify multi-signature")]
    FailedToVerifyMultiSignature,
    #[error("Invalid bitvec from the multi-signature")]
    InvalidBitVec,
    #[error("Failed to verify aggreagated signature")]
    FailedToVerifyAggregatedSignature,
}

/// Helper struct to manage validator information for validation
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(any(test, feature = "fuzzing"), derive(Arbitrary))]
pub struct ValidatorConsensusInfo {
    pub address: AccountAddress,
    pub public_key: PublicKey,
    pub voting_power: u64,
}

impl ValidatorConsensusInfo {
    pub fn new(address: AccountAddress, public_key: PublicKey, voting_power: u64) -> Self {
        ValidatorConsensusInfo {
            address,
            public_key,
            voting_power,
        }
    }

    pub fn public_key(&self) -> &PublicKey {
        &self.public_key
    }
}

/// Reflection of `0x1::types::ValidatorConsensusInfo` in rust.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ValidatorConsensusInfoMoveStruct {
    pub addr: AccountAddress,
    pub pk_bytes: Vec<u8>,
    pub voting_power: u64,
}

impl From<ValidatorConsensusInfo> for ValidatorConsensusInfoMoveStruct {
    fn from(value: ValidatorConsensusInfo) -> Self {
        let ValidatorConsensusInfo {
            address,
            public_key,
            voting_power,
        } = value;
        Self {
            addr: address,
            pk_bytes: public_key.to_bytes().to_vec(),
            voting_power,
        }
    }
}

impl TryFrom<ValidatorConsensusInfoMoveStruct> for ValidatorConsensusInfo {
    type Error = anyhow::Error;

    fn try_from(value: ValidatorConsensusInfoMoveStruct) -> Result<Self, Self::Error> {
        let ValidatorConsensusInfoMoveStruct {
            addr,
            pk_bytes,
            voting_power,
        } = value;
        let public_key = bls12381_keys::PublicKey::try_from(pk_bytes.as_slice())?;
        Ok(Self::new(addr, public_key, voting_power))
    }
}

/// Supports validation of signatures for known authors with individual voting powers. This struct
/// can be used for all signature verification operations including block and network signature
/// verification, respectively.
// Note: The "Clone" trait has been removed intentionally for ValidatorVerifier to ensure that the same
// view of ValidatorVerifier is used across the system. In case a ValidatorVerifier needs to be cloned,
// please use Arc<ValidatorVerifier> instead.
#[derive(Debug, Derivative, Serialize)]
#[derivative(PartialEq, Eq)]
pub struct ValidatorVerifier {
    /// A vector of each validator's on-chain account address to its pubkeys and voting power.
    pub validator_infos: Vec<ValidatorConsensusInfo>,
    /// The minimum voting power required to achieve a quorum
    #[serde(skip)]
    quorum_voting_power: u128,
    /// Total voting power of all validators (cached from address_to_validator_info)
    #[serde(skip)]
    total_voting_power: u128,
    /// In-memory index of account address to its index in the vector, does not go through serde.
    #[serde(skip)]
    address_to_validator_index: HashMap<AccountAddress, usize>,
    /// With optimistic signature verification, we aggregate all the votes on a message and verify at once.
    /// We use this optimization for votes, order votes, commit votes, signed batch info. If the verification fails,
    /// we verify each vote individually, which is a time consuming process. These are the list of voters that have
    /// submitted bad votes that has resulted in having to verify each vote individually. Further votes by these validators
    /// will be verified individually bypassing the optimization.
    #[serde(skip)]
    #[derivative(PartialEq = "ignore")]
    pessimistic_verify_set: DashSet<AccountAddress>,
    /// This is the feature flag indicating whether the optimistic signature verification feature is enabled.
    #[serde(skip)]
    #[derivative(PartialEq = "ignore")]
    optimistic_sig_verification: bool,
    /// The ML-DSA verification key of each validator, in the order of `validator_infos`.
    /// Each key is derived on first use.
    #[cfg(feature = "pq-consensus-any")]
    #[serde(skip)]
    #[derivative(PartialEq = "ignore")]
    pq_verification_keys: Vec<OnceLock<Arc<PqVerificationKey>>>,
}

/// Reconstruct fields from the raw data upon deserialization.
impl<'de> Deserialize<'de> for ValidatorVerifier {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename = "ValidatorVerifier")]
        struct RawValidatorVerifier {
            validator_infos: Vec<ValidatorConsensusInfo>,
        }

        let RawValidatorVerifier { validator_infos } =
            RawValidatorVerifier::deserialize(deserializer)?;

        Ok(ValidatorVerifier::new(validator_infos))
    }
}

impl ValidatorVerifier {
    /// Private constructor to calculate the in-memory index
    fn build_index(
        validator_infos: Vec<ValidatorConsensusInfo>,
        quorum_voting_power: u128,
        total_voting_power: u128,
    ) -> Self {
        let address_to_validator_index = validator_infos
            .iter()
            .enumerate()
            .map(|(index, info)| (info.address, index))
            .collect();
        Self {
            #[cfg(feature = "pq-consensus-any")]
            pq_verification_keys: validator_infos.iter().map(|_| OnceLock::new()).collect(),
            validator_infos,
            quorum_voting_power,
            total_voting_power,
            address_to_validator_index,
            pessimistic_verify_set: DashSet::new(),
            optimistic_sig_verification: false,
        }
    }

    /// Initialize with a map of account address to validator info and set quorum size to
    /// default (`2f + 1`) or zero if `address_to_validator_info` is empty.
    pub fn new(validator_infos: Vec<ValidatorConsensusInfo>) -> Self {
        let total_voting_power = sum_voting_power(&validator_infos);
        let quorum_voting_power = if validator_infos.is_empty() {
            0
        } else {
            total_voting_power * 2 / 3 + 1
        };
        Self::build_index(validator_infos, quorum_voting_power, total_voting_power)
    }

    /// Initializes a validator verifier with a specified quorum voting power.
    pub fn new_with_quorum_voting_power(
        validator_infos: Vec<ValidatorConsensusInfo>,
        quorum_voting_power: u128,
    ) -> Result<Self> {
        let total_voting_power = sum_voting_power(&validator_infos);
        ensure!(
            quorum_voting_power <= total_voting_power,
            "Quorum voting power is greater than the sum of all voting power of authors: {}, \
             quorum_size: {}.",
            quorum_voting_power,
            total_voting_power
        );
        Ok(Self::build_index(
            validator_infos,
            quorum_voting_power,
            total_voting_power,
        ))
    }

    pub fn set_optimistic_sig_verification_flag(&mut self, flag: bool) {
        self.optimistic_sig_verification = flag;
    }

    pub fn add_pessimistic_verify_set(&self, author: AccountAddress) {
        self.pessimistic_verify_set.insert(author);
    }

    pub fn pessimistic_verify_set(&self) -> &DashSet<AccountAddress> {
        &self.pessimistic_verify_set
    }

    /// Helper method to initialize with a single author and public key with quorum voting power 1.
    pub fn new_single(author: AccountAddress, public_key: PublicKey) -> Self {
        let validator_infos = vec![ValidatorConsensusInfo::new(author, public_key, 1)];
        Self::new(validator_infos)
    }

    /// Verify the correctness of a signature of a message by a known author.
    pub fn verify<T: Serialize + CryptoHash>(
        &self,
        author: AccountAddress,
        message: &T,
        signature: &ConsensusSignature,
    ) -> std::result::Result<(), VerifyError> {
        #[cfg(not(feature = "pq-consensus-any"))]
        {
            match self.get_public_key(&author) {
                Some(public_key) => public_key
                    .verify_struct_signature(message, signature)
                    .map_err(|_| VerifyError::InvalidMultiSignature),
                None => Err(VerifyError::UnknownAuthor),
            }
        }
        #[cfg(feature = "pq-consensus-any")]
        {
            let index = *self
                .address_to_validator_index
                .get(&author)
                .ok_or(VerifyError::UnknownAuthor)?;
            // The hybrid scheme needs both parts to verify.
            #[cfg(feature = "pq-consensus-hybrid")]
            let signature = {
                let bls_signature = signature
                    .bls()
                    .map_err(|_| VerifyError::InvalidMultiSignature)?;
                self.validator_infos
                    .get(index)
                    .ok_or(VerifyError::UnknownAuthor)?
                    .public_key()
                    .verify_struct_signature(message, &bls_signature)
                    .map_err(|_| VerifyError::InvalidMultiSignature)?;
                signature.falcon()
            };
            self.pq_verification_key(index)
                .ok_or(VerifyError::UnknownAuthor)?
                .verify(message, signature)
                .map_err(|_| VerifyError::InvalidMultiSignature)
        }
    }

    #[cfg(feature = "pq-consensus-any")]
    fn pq_verification_key(&self, index: usize) -> Option<&PqVerificationKey> {
        let validator = self.validator_infos.get(index)?;
        let key = self.pq_verification_keys.get(index)?;
        Some(
            key.get_or_init(|| pq_verification_key(validator.public_key()))
                .as_ref(),
        )
    }

    /// Verifies each post-quantum signature of `aggregated_signature` against the bytes
    /// that `message_bytes` returns for its position among the signers.
    #[cfg(feature = "pq-consensus-any")]
    fn pq_verify_each<'a>(
        &self,
        aggregated_signature: &AggregateSignature,
        message_bytes: impl Fn(usize) -> &'a [u8] + Sync,
    ) -> bool {
        let Some(multi_signature) = aggregated_signature.sig() else {
            return false;
        };
        #[cfg(not(feature = "pq-consensus-hybrid"))]
        let signatures = multi_signature.signatures();
        #[cfg(feature = "pq-consensus-hybrid")]
        let signatures = multi_signature.falcon_signatures();
        let indices = aggregated_signature
            .get_signers_bitvec()
            .iter_ones()
            .collect_vec();
        if indices.len() != signatures.len() {
            return false;
        }
        let verify_one = |position: usize, index: usize, signature: &PqSignature| {
            self.pq_verification_key(index).is_some_and(|key| {
                key.verify_signing_message(message_bytes(position), signature)
                    .is_ok()
            })
        };
        if signatures.len() < PQ_MIN_SIGNATURES_PER_TASK {
            return indices
                .iter()
                .zip(signatures)
                .enumerate()
                .all(|(position, (index, signature))| verify_one(position, *index, signature));
        }
        PQ_VERIFICATION_POOL.install(|| {
            indices
                .par_iter()
                .zip(signatures.par_iter())
                .enumerate()
                .with_min_len(PQ_MIN_SIGNATURES_PER_TASK)
                .all(|(position, (index, signature))| verify_one(position, *index, signature))
        })
    }

    pub fn optimistic_verify<T: Serialize + CryptoHash, S: VoteSignature>(
        &self,
        author: AccountAddress,
        message: &T,
        signature_with_status: &SignatureWithStatus<S>,
    ) -> std::result::Result<(), VerifyError> {
        if self.get_public_key(&author).is_none() {
            return Err(VerifyError::UnknownAuthor);
        }
        if (!self.optimistic_sig_verification || self.pessimistic_verify_set.contains(&author))
            && !signature_with_status.is_verified()
        {
            // Decompress the signature only now, after the cheap author check.
            signature_with_status
                .lazy_signature()
                .verify(self, author, message)?;
            signature_with_status.set_verified();
        }
        Ok(())
    }

    /// Verifies every signature against `message`, keeping those that hold and adding
    /// the rest's senders to the pessimistic verify set.
    ///
    /// Ignores cached verification status: that flag records *that* a signature
    /// verified, not *which message*, so honoring it would retain cross-message ones.
    pub fn filter_invalid_signatures<T: Send + Sync + Serialize + CryptoHash, S: VoteSignature>(
        &self,
        message: &T,
        signatures: BTreeMap<AccountAddress, SignatureWithStatus<S>>,
    ) -> BTreeMap<AccountAddress, SignatureWithStatus<S>> {
        signatures
            .into_iter()
            .collect_vec()
            .into_par_iter()
            .with_min_len(4) // At least 4 signatures are verified in each task
            .filter_map(|(account_address, signature)| {
                if signature
                    .lazy_signature()
                    .verify(self, account_address, message)
                    .is_ok()
                {
                    signature.set_verified();
                    Some((account_address, signature))
                } else {
                    self.add_pessimistic_verify_set(account_address);
                    None
                }
            })
            .collect()
    }

    // Generates a multi signature or aggregate signature
    // from partial signatures as well as returns the aggregated pub key along with
    // list of pub keys used in signature aggregation.
    pub fn aggregate_signatures<'a>(
        &self,
        signatures: impl Iterator<Item = (&'a AccountAddress, &'a ConsensusSignature)>,
    ) -> Result<AggregateSignature, VerifyError> {
        let mut sigs = vec![];
        let mut masks = BitVec::with_num_bits(self.len() as u16);
        for (addr, sig) in signatures {
            let index = *self
                .address_to_validator_index
                .get(addr)
                .ok_or(VerifyError::UnknownAuthor)?;
            masks.set(index as u16);
            sigs.push((index, sig.clone()));
        }
        #[cfg(not(feature = "pq-consensus-any"))]
        // Perform an optimistic aggregation of the signatures without verification.
        let aggregated_sig =
            bls12381::Signature::aggregate(sigs.into_iter().map(|(_, sig)| sig).collect())
                .map_err(|_| VerifyError::FailedToAggregateSignature)?;
        #[cfg(feature = "pq-consensus-any")]
        // ML-DSA has no aggregation. Keep each signature, in the order of the bitmask.
        let aggregated_sig = {
            sigs.sort_by_key(|(index, _)| *index);
            let sigs = sigs.into_iter().map(|(_, sig)| sig).collect_vec();
            #[cfg(not(feature = "pq-consensus-hybrid"))]
            {
                ConsensusMultiSignature::new(sigs)
            }
            // The hybrid scheme aggregates the BLS parts, optimistically like the BLS scheme.
            #[cfg(feature = "pq-consensus-hybrid")]
            {
                ConsensusMultiSignature::aggregate(sigs)
                    .map_err(|_| VerifyError::FailedToAggregateSignature)?
            }
        };

        Ok(AggregateSignature::new(masks, Some(aggregated_sig)))
    }

    pub fn get_ordered_account_addresses(&self) -> Vec<AccountAddress> {
        self.get_ordered_account_addresses_iter().collect_vec()
    }

    /// This function will successfully return when at least quorum_size signatures of known authors
    /// are successfully verified. It creates an aggregated public key using the voter bitmask passed
    /// in the multi-signature and verifies the message passed in the multi-signature using the aggregated
    /// public key.
    pub fn verify_multi_signatures<T: CryptoHash + Serialize>(
        &self,
        message: &T,
        multi_signature: &AggregateSignature,
    ) -> std::result::Result<(), VerifyError> {
        self.verify_multi_signatures_with_threshold(message, multi_signature, true)
    }

    /// Verifies a multi-signature whose signers have 2f+1 voting power
    /// (`check_super_majority`) or f+1 voting power.
    pub fn verify_multi_signatures_with_threshold<T: CryptoHash + Serialize>(
        &self,
        message: &T,
        multi_signature: &AggregateSignature,
        check_super_majority: bool,
    ) -> std::result::Result<(), VerifyError> {
        // Verify the number of signature is not greater than expected.
        Self::check_num_of_voters(self.len() as u16, multi_signature.get_signers_bitvec())?;
        let mut pub_keys = vec![];
        let mut authors = vec![];
        for index in multi_signature.get_signers_bitvec().iter_ones() {
            let validator = self
                .validator_infos
                .get(index)
                .ok_or(VerifyError::UnknownAuthor)?;
            authors.push(validator.address);
            pub_keys.push(validator.public_key());
        }
        // Verify the quorum voting power of the authors
        self.check_voting_power(authors.iter(), check_super_majority)?;
        #[cfg(any(test, feature = "fuzzing"))]
        {
            if self.quorum_voting_power == 0 {
                // This should happen only in case of tests.
                // TODO(skedia): Clean up the test behaviors to not rely on empty signature
                // verification
                return Ok(());
            }
        }
        #[cfg(not(feature = "pq-consensus-any"))]
        {
            // Verify empty multi signature. Decompression of the G2 point is
            // deferred to here, after the cheap structural checks above.
            let multi_sig = multi_signature
                .decompressed_sig()
                .map_err(|_| VerifyError::InvalidMultiSignature)?
                .ok_or(VerifyError::EmptySignature)?;
            // Verify the optimistically aggregated signature.
            let aggregated_key =
                PublicKey::aggregate(pub_keys).map_err(|_| VerifyError::FailedToAggregatePubKey)?;

            multi_sig
                .verify(message, &aggregated_key)
                .map_err(|_| VerifyError::InvalidMultiSignature)?;
            Ok(())
        }
        #[cfg(feature = "pq-consensus-any")]
        {
            if multi_signature.sig().is_none() {
                return Err(VerifyError::EmptySignature);
            }
            // The hybrid scheme needs the BLS aggregate to verify too.
            #[cfg(feature = "pq-consensus-hybrid")]
            {
                let bls_signature = multi_signature
                    .sig()
                    .as_ref()
                    .ok_or(VerifyError::EmptySignature)?
                    .bls()
                    .map_err(|_| VerifyError::InvalidMultiSignature)?;
                let aggregated_key = PublicKey::aggregate(pub_keys)
                    .map_err(|_| VerifyError::FailedToAggregatePubKey)?;
                bls_signature
                    .verify(message, &aggregated_key)
                    .map_err(|_| VerifyError::InvalidMultiSignature)?;
            }
            let bytes = signing_message(message).map_err(|_| VerifyError::InvalidMultiSignature)?;
            if self.pq_verify_each(multi_signature, |_| bytes.as_slice()) {
                Ok(())
            } else {
                Err(VerifyError::InvalidMultiSignature)
            }
        }
    }

    pub fn verify_aggregate_signatures<T: CryptoHash + Serialize>(
        &self,
        messages: &[&T],
        aggregated_signature: &AggregateSignature,
    ) -> std::result::Result<(), VerifyError> {
        // Verify the number of signature is not greater than expected.
        Self::check_num_of_voters(self.len() as u16, aggregated_signature.get_signers_bitvec())?;
        let mut pub_keys = vec![];
        let mut authors = vec![];
        for index in aggregated_signature.get_signers_bitvec().iter_ones() {
            let validator = self
                .validator_infos
                .get(index)
                .ok_or(VerifyError::UnknownAuthor)?;
            authors.push(validator.address);
            pub_keys.push(validator.public_key());
        }
        // Verify the quorum voting power of the authors
        self.check_voting_power(authors.iter(), true)?;
        #[cfg(not(feature = "pq-consensus-any"))]
        {
            // Verify empty aggregated signature. Decompression of the G2 point is
            // deferred to here, after the cheap structural checks above.
            let aggregated_sig = aggregated_signature
                .decompressed_sig()
                .map_err(|_| VerifyError::InvalidAggregatedSignature)?
                .ok_or(VerifyError::EmptySignature)?;

            aggregated_sig
                .verify_aggregate(messages, &pub_keys)
                .map_err(|_| VerifyError::InvalidAggregatedSignature)?;
            Ok(())
        }
        #[cfg(feature = "pq-consensus-any")]
        {
            if aggregated_signature.sig().is_none() {
                return Err(VerifyError::EmptySignature);
            }
            if messages.len() != authors.len() {
                return Err(VerifyError::InvalidAggregatedSignature);
            }
            // The hybrid scheme needs the BLS aggregate to verify too.
            #[cfg(feature = "pq-consensus-hybrid")]
            aggregated_signature
                .sig()
                .as_ref()
                .ok_or(VerifyError::EmptySignature)?
                .bls()
                .map_err(|_| VerifyError::InvalidAggregatedSignature)?
                .verify_aggregate(messages, &pub_keys)
                .map_err(|_| VerifyError::InvalidAggregatedSignature)?;
            let bytes = messages
                .iter()
                .map(|message| signing_message(*message))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|_| VerifyError::InvalidAggregatedSignature)?;
            if self.pq_verify_each(aggregated_signature, |position| bytes[position].as_slice()) {
                Ok(())
            } else {
                Err(VerifyError::InvalidAggregatedSignature)
            }
        }
    }

    /// Ensure there are not more than the maximum expected voters (all possible signatures).
    pub(crate) fn check_num_of_voters(
        num_validators: u16,
        bitvec: &BitVec,
    ) -> std::result::Result<(), VerifyError> {
        if bitvec.num_buckets() != BitVec::required_buckets(num_validators) {
            return Err(VerifyError::InvalidBitVec);
        }
        if let Some(last_bit) = bitvec.last_set_bit() {
            if last_bit >= num_validators {
                return Err(VerifyError::InvalidBitVec);
            }
        }
        Ok(())
    }

    /// Sum voting power for valid accounts, exiting early for unknown authors
    pub fn sum_voting_power<'a>(
        &self,
        authors: impl Iterator<Item = &'a AccountAddress>,
    ) -> std::result::Result<u128, VerifyError> {
        let mut aggregated_voting_power = 0;
        for account_address in authors {
            match self.get_voting_power(account_address) {
                Some(voting_power) => aggregated_voting_power += voting_power as u128,
                None => return Err(VerifyError::UnknownAuthor),
            }
        }
        Ok(aggregated_voting_power)
    }

    /// Ensure there is at least quorum_voting_power in the provided signatures and there
    /// are only known authors. According to the threshold verification policy,
    /// invalid public keys are not allowed.
    pub fn check_voting_power<'a>(
        &self,
        authors: impl Iterator<Item = &'a AccountAddress>,
        check_super_majority: bool,
    ) -> std::result::Result<u128, VerifyError> {
        let aggregated_voting_power = self.sum_voting_power(authors)?;
        self.check_aggregated_voting_power(aggregated_voting_power, check_super_majority)
    }

    pub fn check_aggregated_voting_power(
        &self,
        aggregated_voting_power: u128,
        check_super_majority: bool,
    ) -> std::result::Result<u128, VerifyError> {
        let target = if check_super_majority {
            self.quorum_voting_power
        } else {
            self.total_voting_power - self.quorum_voting_power + 1
        };

        if aggregated_voting_power < target {
            return Err(VerifyError::TooLittleVotingPower {
                voting_power: aggregated_voting_power,
                expected_voting_power: target,
            });
        }
        Ok(aggregated_voting_power)
    }

    pub fn aggregate_signature_authors(
        &self,
        aggregated_signature: &AggregateSignature,
    ) -> Vec<&AccountAddress> {
        let mut authors = vec![];
        for index in aggregated_signature.get_signers_bitvec().iter_ones() {
            if let Some(validator) = self.validator_infos.get(index) {
                authors.push(&validator.address);
            }
        }
        authors
    }

    /// Returns the public key for this address.
    pub fn get_public_key(&self, author: &AccountAddress) -> Option<PublicKey> {
        self.address_to_validator_index
            .get(author)
            .map(|index| self.validator_infos[*index].public_key().clone())
    }

    /// Returns the voting power for this address.
    pub fn get_voting_power(&self, author: &AccountAddress) -> Option<u64> {
        self.address_to_validator_index
            .get(author)
            .map(|index| self.validator_infos[*index].voting_power)
    }

    /// Returns an ordered list of account addresses as an `Iterator`.
    pub fn get_ordered_account_addresses_iter(&self) -> impl Iterator<Item = AccountAddress> + '_ {
        self.validator_infos.iter().map(|info| info.address)
    }

    #[cfg(feature = "pq-consensus-falcon-bls-quorum-store")]
    pub(crate) fn validator_infos(&self) -> &[ValidatorConsensusInfo] {
        &self.validator_infos
    }

    /// Returns the number of authors to be validated.
    pub fn len(&self) -> usize {
        self.validator_infos.len()
    }

    /// Is there at least one author?
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns quorum voting power.
    pub fn quorum_voting_power(&self) -> u128 {
        self.quorum_voting_power
    }

    /// Returns total voting power.
    pub fn total_voting_power(&self) -> u128 {
        self.total_voting_power
    }

    pub fn address_to_validator_index(&self) -> &HashMap<AccountAddress, usize> {
        &self.address_to_validator_index
    }
}

/// Returns sum of voting power from Map of validator account addresses, validator consensus info
fn sum_voting_power(address_to_validator_info: &[ValidatorConsensusInfo]) -> u128 {
    address_to_validator_info.iter().fold(0, |sum, x| {
        sum.checked_add(x.voting_power as u128)
            .expect("sum of all voting power is greater than u64::max")
    })
}

impl fmt::Display for ValidatorVerifier {
    fn fmt(&self, f: &mut fmt::Formatter) -> std::fmt::Result {
        // Bound the number of validators to avoid excessive output
        const MAX_VALIDATORS_TO_DISPLAY: usize = 300;

        // Display the validator set
        write!(f, "ValidatorSet: [")?;
        for info in self.validator_infos.iter().take(MAX_VALIDATORS_TO_DISPLAY) {
            write!(
                f,
                "{}: {}, ",
                info.address.short_str_lossless(),
                info.voting_power
            )?;
        }
        if self.validator_infos.len() > MAX_VALIDATORS_TO_DISPLAY {
            write!(f, "... ({} total validators)", self.validator_infos.len())?;
        }
        write!(f, "]")
    }
}

/// This does the conversion between move data to the rust data
impl From<&ValidatorSet> for ValidatorVerifier {
    fn from(validator_set: &ValidatorSet) -> Self {
        let sorted_validator_infos: BTreeMap<u64, ValidatorConsensusInfo> = validator_set
            .payload()
            .map(|info| {
                (
                    info.config().validator_index,
                    ValidatorConsensusInfo::new(
                        info.account_address,
                        info.consensus_public_key().clone(),
                        info.consensus_voting_power(),
                    ),
                )
            })
            .collect();
        let validator_infos: Vec<_> = sorted_validator_infos.values().cloned().collect();
        for info in validator_set.payload() {
            assert_eq!(
                validator_infos[info.config().validator_index as usize].address,
                info.account_address
            );
        }
        ValidatorVerifier::new(validator_infos)
    }
}

#[cfg(any(test, feature = "fuzzing"))]
impl From<&ValidatorVerifier> for ValidatorSet {
    fn from(verifier: &ValidatorVerifier) -> Self {
        ValidatorSet::new(
            verifier
                .get_ordered_account_addresses_iter()
                .enumerate()
                .map(|(index, addr)| {
                    crate::validator_info::ValidatorInfo::new_with_test_network_keys(
                        addr,
                        verifier.get_public_key(&addr).unwrap(),
                        verifier.get_voting_power(&addr).unwrap(),
                        index as u64,
                    )
                })
                .collect(),
        )
    }
}

/// Helper function to generate LedgerInfoWithSignature from a set of validator signers used for testing
#[cfg(any(test, feature = "fuzzing"))]
pub fn generate_validator_verifier(validators: &[ValidatorSigner]) -> ValidatorVerifier {
    let validator_consensus_info = validators
        .iter()
        .map(|signer| ValidatorConsensusInfo::new(signer.author(), signer.public_key(), 1))
        .collect();

    ValidatorVerifier::new_with_quorum_voting_power(
        validator_consensus_info,
        validators.len() as u128 / 2,
    )
    .expect("Incorrect quorum size.")
}

/// Helper function to get random validator signers and a corresponding validator verifier for
/// testing.  If custom_voting_power_quorum is not None, set a custom voting power quorum amount.
/// With pseudo_random_account_address enabled, logs show `0 -> [0000]`, `1 -> [1000]`
#[cfg(any(test, feature = "fuzzing"))]
pub fn random_validator_verifier(
    count: usize,
    custom_voting_power_quorum: Option<u128>,
    pseudo_random_account_address: bool,
) -> (Vec<ValidatorSigner>, ValidatorVerifier) {
    random_validator_verifier_with_voting_power(
        count,
        custom_voting_power_quorum,
        pseudo_random_account_address,
        &[],
    )
}

/// Helper function to get random validator signers and a corresponding validator verifier for
/// testing.  If custom_voting_power_quorum is not None, set a custom voting power quorum amount.
/// With pseudo_random_account_address enabled, logs show `0 -> [0000]`, `1 -> [1000]`
/// `voting_power` is optional in that if it's empty then a voting power of 1 is used.
#[cfg(any(test, feature = "fuzzing"))]
pub fn random_validator_verifier_with_voting_power(
    count: usize,
    custom_voting_power_quorum: Option<u128>,
    pseudo_random_account_address: bool,
    voting_power: &[u64],
) -> (Vec<ValidatorSigner>, ValidatorVerifier) {
    let mut signers = Vec::new();
    let mut validator_infos = vec![];
    for i in 0..count {
        let random_signer = if pseudo_random_account_address {
            ValidatorSigner::from_int(i as u8)
        } else {
            ValidatorSigner::random([i as u8; 32])
        };
        validator_infos.push(ValidatorConsensusInfo::new(
            random_signer.author(),
            random_signer.public_key(),
            *voting_power.get(i).unwrap_or(&1),
        ));
        signers.push(random_signer);
    }
    (signers, match custom_voting_power_quorum {
        Some(custom_voting_power_quorum) => ValidatorVerifier::new_with_quorum_voting_power(
            validator_infos,
            custom_voting_power_quorum,
        )
        .expect("Unable to create testing validator verifier"),
        None => ValidatorVerifier::new(validator_infos),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{aggregate_signature::PartialSignatures, validator_signer::ValidatorSigner};
    use aptos_crypto::test_utils::{TestAptosCrypto, TEST_SEED};
    use proptest::{collection::vec, prelude::*};
    use std::collections::BTreeMap;

    #[test]
    fn test_check_voting_power() {
        let total = 10;
        let minority = (total - 1) / 3 + 1;
        let majority = total * 2 / 3 + 1;
        let (validator_signers, validator_verifier) = random_validator_verifier(total, None, false);
        let mut author_to_signature_map = BTreeMap::new();

        let dummy_struct = TestAptosCrypto("Hello, World".to_string());
        for (i, validator) in validator_signers.iter().enumerate() {
            if i < minority {
                assert_eq!(
                    validator_verifier.check_voting_power(author_to_signature_map.keys(), false),
                    Err(VerifyError::TooLittleVotingPower {
                        voting_power: i as u128,
                        expected_voting_power: minority as u128,
                    }),
                );
                assert_eq!(
                    validator_verifier.check_voting_power(author_to_signature_map.keys(), true),
                    Err(VerifyError::TooLittleVotingPower {
                        voting_power: i as u128,
                        expected_voting_power: majority as u128,
                    })
                );
            } else if i < majority {
                assert_eq!(
                    validator_verifier.check_voting_power(author_to_signature_map.keys(), false),
                    Ok(i as u128),
                );
                assert_eq!(
                    validator_verifier.check_voting_power(author_to_signature_map.keys(), true),
                    Err(VerifyError::TooLittleVotingPower {
                        voting_power: i as u128,
                        expected_voting_power: majority as u128,
                    })
                );
            } else {
                assert_eq!(
                    validator_verifier.check_voting_power(author_to_signature_map.keys(), false),
                    Ok(i as u128),
                );
                assert_eq!(
                    validator_verifier.check_voting_power(author_to_signature_map.keys(), true),
                    Ok(i as u128),
                );
            }
            author_to_signature_map
                .insert(validator.author(), validator.sign(&dummy_struct).unwrap());
        }
    }

    proptest! {
        #[test]
        fn test_check_num_of_voters(
            num_validator in any::<u16>(),
            bits in vec(any::<bool>(), 0..u16::MAX as usize),
        ) {
            let bitvec = BitVec::from(bits);
            if BitVec::required_buckets(num_validator) == bitvec.num_buckets() && num_validator > bitvec.last_set_bit().unwrap_or(0) {
                assert_eq!(ValidatorVerifier::check_num_of_voters(num_validator, &bitvec), Ok(()));
            } else {
                assert_eq!(ValidatorVerifier::check_num_of_voters(num_validator, &bitvec), Err(VerifyError::InvalidBitVec));
            }
        }
    }

    #[test]
    fn test_validator() {
        let validator_signer = ValidatorSigner::random(TEST_SEED);
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());
        let signature = validator_signer.sign(&dummy_struct).unwrap();
        let validator =
            ValidatorVerifier::new_single(validator_signer.author(), validator_signer.public_key());
        assert_eq!(
            validator.verify(validator_signer.author(), &dummy_struct, &signature),
            Ok(())
        );
        let unknown_validator_signer = ValidatorSigner::random([1; 32]);
        let unknown_signature = unknown_validator_signer.sign(&dummy_struct).unwrap();
        assert_eq!(
            validator.verify(
                unknown_validator_signer.author(),
                &dummy_struct,
                &unknown_signature
            ),
            Err(VerifyError::UnknownAuthor)
        );
        assert_eq!(
            validator.verify(validator_signer.author(), &dummy_struct, &unknown_signature),
            Err(VerifyError::InvalidMultiSignature)
        );
    }

    #[test]
    fn test_invalid_multi_signatures() {
        let validator_signer = ValidatorSigner::random(TEST_SEED);
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());
        let validator =
            ValidatorVerifier::new_single(validator_signer.author(), validator_signer.public_key());

        // Generate a multi-sig from invalid signer and ensure verify_mutli_signatures fails.
        let unknown_validator_signer = ValidatorSigner::random([1; 32]);
        let unknown_signature = unknown_validator_signer.sign(&dummy_struct).unwrap();
        let unknown_validator = ValidatorVerifier::new_single(
            unknown_validator_signer.author(),
            unknown_validator_signer.public_key(),
        );
        let mut partial_sig = PartialSignatures::empty();
        partial_sig.add_signature(unknown_validator_signer.author(), unknown_signature);

        let multi_sig = unknown_validator
            .aggregate_signatures(partial_sig.signatures().iter())
            .unwrap();

        assert_eq!(
            validator.verify_multi_signatures(&dummy_struct, &multi_sig),
            Err(VerifyError::InvalidMultiSignature)
        );
    }

    #[test]
    fn test_verify_empty_signature() {
        let validator_signer = ValidatorSigner::random(TEST_SEED);
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());
        let validator =
            ValidatorVerifier::new_single(validator_signer.author(), validator_signer.public_key());

        assert_eq!(
            validator.verify_multi_signatures(
                &dummy_struct,
                &AggregateSignature::new(BitVec::from(vec![true]), None)
            ),
            Err(VerifyError::EmptySignature)
        );
    }

    #[test]
    fn test_insufficient_voting_power() {
        let validator_signer = ValidatorSigner::random(TEST_SEED);
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());
        let validator =
            ValidatorVerifier::new_single(validator_signer.author(), validator_signer.public_key());

        assert_eq!(
            // This should fail with insufficient quorum voting power.
            validator.verify_multi_signatures(
                &dummy_struct,
                &AggregateSignature::new(BitVec::from(vec![false]), None)
            ),
            Err(VerifyError::TooLittleVotingPower {
                voting_power: 0,
                expected_voting_power: 1
            })
        );
    }

    #[test]
    fn test_verify_multi_signatures_with_minority_quorum() {
        const NUM_SIGNERS: u8 = 7;
        let validator_signers: Vec<ValidatorSigner> = (0..NUM_SIGNERS)
            .map(|i| ValidatorSigner::random([i; 32]))
            .collect();
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());
        let validator_infos = validator_signers
            .iter()
            .map(|validator| {
                ValidatorConsensusInfo::new(validator.author(), validator.public_key(), 1)
            })
            .collect();
        // The quorum is 5 of 7, so f+1 is 7 - 5 + 1 = 3.
        let validator_verifier =
            ValidatorVerifier::new_with_quorum_voting_power(validator_infos, 5)
                .expect("Incorrect quorum size.");
        let aggregate = |num_signers: usize| {
            let mut partial_signature = PartialSignatures::empty();
            for validator in validator_signers.iter().take(num_signers) {
                partial_signature
                    .add_signature(validator.author(), validator.sign(&dummy_struct).unwrap());
            }
            validator_verifier
                .aggregate_signatures(partial_signature.signatures_iter())
                .unwrap()
        };

        let three_signers = aggregate(3);
        assert_eq!(
            validator_verifier.verify_multi_signatures_with_threshold(
                &dummy_struct,
                &three_signers,
                false
            ),
            Ok(())
        );
        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &three_signers),
            Err(VerifyError::TooLittleVotingPower {
                voting_power: 3,
                expected_voting_power: 5
            })
        );
        assert_eq!(
            validator_verifier.verify_multi_signatures_with_threshold(
                &dummy_struct,
                &aggregate(2),
                false
            ),
            Err(VerifyError::TooLittleVotingPower {
                voting_power: 2,
                expected_voting_power: 3
            })
        );
    }

    #[test]
    fn test_equal_vote_quorum_validators() {
        const NUM_SIGNERS: u8 = 7;
        // Generate NUM_SIGNERS random signers.
        let validator_signers: Vec<ValidatorSigner> = (0..NUM_SIGNERS)
            .map(|i| ValidatorSigner::random([i; 32]))
            .collect();
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());

        // Create a map from authors to public keys with equal voting power.
        let mut validator_infos = vec![];
        for validator in validator_signers.iter() {
            validator_infos.push(ValidatorConsensusInfo::new(
                validator.author(),
                validator.public_key(),
                1,
            ));
        }

        // Create a map from author to signatures.
        let mut partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter() {
            partial_signature
                .add_signature(validator.author(), validator.sign(&dummy_struct).unwrap());
        }

        // Let's assume our verifier needs to satisfy at least 5 signatures from the original
        // NUM_SIGNERS.
        let validator_verifier =
            ValidatorVerifier::new_with_quorum_voting_power(validator_infos, 5)
                .expect("Incorrect quorum size.");

        let mut aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        assert_eq!(
            aggregated_signature.get_signers_bitvec().num_buckets(),
            BitVec::required_buckets(validator_verifier.validator_infos.len() as u16)
        );
        // Check against signatures == N; this will pass.
        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &aggregated_signature),
            Ok(())
        );

        // Add an extra unknown signer, signatures > N; this will fail.
        let unknown_validator_signer = ValidatorSigner::random([NUM_SIGNERS + 1; 32]);
        let unknown_signature = unknown_validator_signer.sign(&dummy_struct).unwrap();
        partial_signature
            .add_signature(unknown_validator_signer.author(), unknown_signature.clone());

        assert_eq!(
            validator_verifier.aggregate_signatures(partial_signature.signatures_iter()),
            Err(VerifyError::UnknownAuthor)
        );

        // Add 5 valid signers only (quorum threshold is met); this will pass.
        partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter().take(5) {
            partial_signature
                .add_signature(validator.author(), validator.sign(&dummy_struct).unwrap());
        }
        aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        assert_eq!(
            aggregated_signature.get_signers_bitvec().num_buckets(),
            BitVec::required_buckets(validator_verifier.validator_infos.len() as u16)
        );
        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &aggregated_signature),
            Ok(())
        );

        // Add an unknown signer, but quorum is satisfied and signatures <= N; this will fail as we
        // don't tolerate invalid signatures.
        partial_signature
            .add_signature(unknown_validator_signer.author(), unknown_signature.clone());

        assert_eq!(
            validator_verifier.aggregate_signatures(partial_signature.signatures_iter()),
            Err(VerifyError::UnknownAuthor)
        );

        // Add 4 valid signers only (quorum threshold is NOT met); this will fail.
        partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter().take(4) {
            partial_signature
                .add_signature(validator.author(), validator.sign(&dummy_struct).unwrap());
        }
        aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        assert_eq!(
            aggregated_signature.get_signers_bitvec().num_buckets(),
            BitVec::required_buckets(validator_verifier.validator_infos.len() as u16)
        );
        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &aggregated_signature),
            Err(VerifyError::TooLittleVotingPower {
                voting_power: 4,
                expected_voting_power: 5
            })
        );

        // Add an unknown signer, we have 5 signers, but one of them is invalid; this will fail.
        partial_signature.add_signature(unknown_validator_signer.author(), unknown_signature);
        assert_eq!(
            validator_verifier.aggregate_signatures(partial_signature.signatures_iter()),
            Err(VerifyError::UnknownAuthor)
        );
    }

    #[test]
    fn test_unequal_vote_quorum_validators() {
        const NUM_SIGNERS: u8 = 4;
        // Generate NUM_SIGNERS random signers.
        let validator_signers: Vec<ValidatorSigner> = (0..NUM_SIGNERS)
            .map(|i| ValidatorSigner::random([i; 32]))
            .collect();
        let dummy_struct = TestAptosCrypto("Hello, World".to_string());

        // Create a map from authors to public keys with increasing weights (0, 1, 2, 3) and
        // a map of author to signature.
        let mut validator_infos = vec![];
        let mut partial_signature = PartialSignatures::empty();
        for (i, validator_signer) in validator_signers.iter().enumerate() {
            validator_infos.push(ValidatorConsensusInfo::new(
                validator_signer.author(),
                validator_signer.public_key(),
                i as u64,
            ));
            partial_signature.add_signature(
                validator_signer.author(),
                validator_signer.sign(&dummy_struct).unwrap(),
            );
        }

        // Let's assume our verifier needs to satisfy at least 5 quorum voting power
        let validator_verifier =
            ValidatorVerifier::new_with_quorum_voting_power(validator_infos, 5)
                .expect("Incorrect quorum size.");

        let mut aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();

        // Check against all signatures (6 voting power); this will pass.
        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &aggregated_signature),
            Ok(())
        );

        // Add an extra unknown signer, signatures > N; this will fail.
        let unknown_validator_signer = ValidatorSigner::random([NUM_SIGNERS + 1; 32]);
        let unknown_signature = unknown_validator_signer.sign(&dummy_struct).unwrap();
        partial_signature
            .add_signature(unknown_validator_signer.author(), unknown_signature.clone());

        assert_eq!(
            validator_verifier.aggregate_signatures(partial_signature.signatures_iter()),
            Err(VerifyError::UnknownAuthor)
        );

        // Add 5 voting power signers only (quorum threshold is met) with (2, 3) ; this will pass.
        let mut partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter().skip(2) {
            partial_signature
                .add_signature(validator.author(), validator.sign(&dummy_struct).unwrap());
        }

        aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();

        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &aggregated_signature),
            Ok(())
        );

        // Add an unknown signer, but quorum is satisfied and signatures <= N; this will fail as we
        // don't tolerate invalid signatures.
        partial_signature
            .add_signature(unknown_validator_signer.author(), unknown_signature.clone());
        assert_eq!(
            validator_verifier.aggregate_signatures(partial_signature.signatures_iter()),
            Err(VerifyError::UnknownAuthor)
        );

        // Add first 3 valid signers only (quorum threshold is NOT met); this will fail.
        let mut partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter().take(3) {
            partial_signature
                .add_signature(validator.author(), validator.sign(&dummy_struct).unwrap());
        }
        aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        assert_eq!(
            validator_verifier.verify_multi_signatures(&dummy_struct, &aggregated_signature),
            Err(VerifyError::TooLittleVotingPower {
                voting_power: 3,
                expected_voting_power: 5
            })
        );

        // Add an unknown signer, we have 5 signers, but one of them is invalid; this will fail.
        partial_signature.add_signature(unknown_validator_signer.author(), unknown_signature);
        assert_eq!(
            validator_verifier.aggregate_signatures(partial_signature.signatures_iter()),
            Err(VerifyError::UnknownAuthor)
        );
    }

    #[cfg(all(feature = "pq-consensus-any", not(feature = "pq-consensus-hybrid")))]
    fn pq_signatures(aggregated_signature: &AggregateSignature) -> Vec<ConsensusSignature> {
        aggregated_signature
            .sig()
            .as_ref()
            .unwrap()
            .signatures()
            .to_vec()
    }

    /// A certificate holds one ML-DSA signature per signer, in bitmask order. Every
    /// signature must verify against the validator at its position.
    #[cfg(all(feature = "pq-consensus-any", not(feature = "pq-consensus-hybrid")))]
    #[test]
    fn test_pq_multi_signatures() {
        // Random addresses, so the address order differs from the validator index order.
        let (validator_signers, validator_verifier) = random_validator_verifier(7, None, false);
        let message = TestAptosCrypto("Hello, World".to_string());
        let mut partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter().take(5) {
            partial_signature.add_signature(validator.author(), validator.sign(&message).unwrap());
        }
        let aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        let bitmask = aggregated_signature.get_signers_bitvec().clone();
        let signatures = pq_signatures(&aggregated_signature);
        assert_eq!(signatures.len(), 5);
        assert_eq!(
            validator_verifier.verify_multi_signatures(&message, &aggregated_signature),
            Ok(())
        );
        assert_eq!(
            validator_verifier.verify_multi_signatures(
                &TestAptosCrypto("Goodbye".to_string()),
                &aggregated_signature
            ),
            Err(VerifyError::InvalidMultiSignature)
        );

        let mut swapped = signatures.clone();
        swapped.swap(0, 1);
        let mut truncated = signatures.clone();
        truncated.pop();
        let mut replaced = signatures;
        replaced[2] = validator_signers[6].sign(&message).unwrap();
        for bad_signatures in [swapped, truncated, replaced] {
            assert_eq!(
                validator_verifier.verify_multi_signatures(
                    &message,
                    &AggregateSignature::new(
                        bitmask.clone(),
                        Some(ConsensusMultiSignature::new(bad_signatures))
                    )
                ),
                Err(VerifyError::InvalidMultiSignature)
            );
        }
    }

    /// A timeout certificate holds signatures on different messages, one per signer.
    #[cfg(feature = "pq-consensus-any")]
    #[test]
    fn test_pq_aggregate_signatures() {
        let (validator_signers, validator_verifier) = random_validator_verifier(4, None, true);
        // With pseudo random addresses, the address order is the validator index order.
        let messages = (0..3)
            .map(|i| TestAptosCrypto(format!("message {i}")))
            .collect_vec();
        let mut partial_signature = PartialSignatures::empty();
        for (validator, message) in validator_signers.iter().zip(messages.iter()) {
            partial_signature.add_signature(validator.author(), validator.sign(message).unwrap());
        }
        let aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        let message_refs = messages.iter().collect_vec();
        assert_eq!(
            validator_verifier.verify_aggregate_signatures(&message_refs, &aggregated_signature),
            Ok(())
        );

        let mut wrong_order = message_refs.clone();
        wrong_order.swap(0, 1);
        assert_eq!(
            validator_verifier.verify_aggregate_signatures(&wrong_order, &aggregated_signature),
            Err(VerifyError::InvalidAggregatedSignature)
        );
        assert_eq!(
            validator_verifier
                .verify_aggregate_signatures(&message_refs[..2], &aggregated_signature),
            Err(VerifyError::InvalidAggregatedSignature)
        );
    }

    /// A hybrid signature holds only if its BLS part and its Falcon part both hold.
    #[cfg(feature = "pq-consensus-hybrid")]
    #[test]
    fn test_hybrid_signature_needs_both_parts() {
        let (validator_signers, validator_verifier) = random_validator_verifier(4, None, false);
        let message = TestAptosCrypto("Hello, World".to_string());
        let author = validator_signers[0].author();
        let signature = validator_signers[0].sign(&message).unwrap();
        assert_eq!(
            validator_verifier.verify(author, &message, &signature),
            Ok(())
        );

        // The parts that another validator makes on the same message.
        let other = validator_signers[1].sign(&message).unwrap();
        let bad_bls = ConsensusSignature::new(&other.bls().unwrap(), signature.falcon().clone());
        let bad_falcon = ConsensusSignature::new(&signature.bls().unwrap(), other.falcon().clone());
        for bad_signature in [bad_bls, bad_falcon] {
            assert_eq!(
                validator_verifier.verify(author, &message, &bad_signature),
                Err(VerifyError::InvalidMultiSignature)
            );
        }
    }

    /// A hybrid certificate holds one BLS aggregate and one Falcon signature per signer, in
    /// bitmask order. The aggregate and every Falcon signature must verify.
    #[cfg(feature = "pq-consensus-hybrid")]
    #[test]
    fn test_hybrid_multi_signatures() {
        // Random addresses, so the address order differs from the validator index order.
        let (validator_signers, validator_verifier) = random_validator_verifier(7, None, false);
        let message = TestAptosCrypto("Hello, World".to_string());
        let mut partial_signature = PartialSignatures::empty();
        for validator in validator_signers.iter().take(5) {
            partial_signature.add_signature(validator.author(), validator.sign(&message).unwrap());
        }
        let aggregated_signature = validator_verifier
            .aggregate_signatures(partial_signature.signatures_iter())
            .unwrap();
        let bitmask = aggregated_signature.get_signers_bitvec().clone();
        let multi_signature = aggregated_signature.sig().clone().unwrap();
        let bls_aggregate = multi_signature.bls().unwrap();
        let falcon_signatures = multi_signature.falcon_signatures().to_vec();
        assert_eq!(falcon_signatures.len(), 5);
        assert_eq!(
            validator_verifier.verify_multi_signatures(&message, &aggregated_signature),
            Ok(())
        );
        assert_eq!(
            validator_verifier.verify_multi_signatures(
                &TestAptosCrypto("Goodbye".to_string()),
                &aggregated_signature
            ),
            Err(VerifyError::InvalidMultiSignature)
        );

        let outsider = validator_signers[6].sign(&message).unwrap();
        let verify = |bls: &aptos_crypto::bls12381::Signature, falcon: Vec<PqSignature>| {
            validator_verifier.verify_multi_signatures(
                &message,
                &AggregateSignature::new(
                    bitmask.clone(),
                    Some(ConsensusMultiSignature::new(bls, falcon)),
                ),
            )
        };

        // A valid BLS aggregate with bad Falcon signatures.
        let mut swapped = falcon_signatures.clone();
        swapped.swap(0, 1);
        let mut truncated = falcon_signatures.clone();
        truncated.pop();
        let mut replaced = falcon_signatures.clone();
        replaced[2] = outsider.falcon().clone();
        for bad_falcon_signatures in [swapped, truncated, replaced] {
            assert_eq!(
                verify(&bls_aggregate, bad_falcon_signatures),
                Err(VerifyError::InvalidMultiSignature)
            );
        }

        // Valid Falcon signatures with a bad BLS aggregate.
        assert_eq!(
            verify(&outsider.bls().unwrap(), falcon_signatures),
            Err(VerifyError::InvalidMultiSignature)
        );
    }
}
