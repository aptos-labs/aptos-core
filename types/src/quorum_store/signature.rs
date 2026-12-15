// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#[cfg(not(feature = "pq-consensus-falcon-bls-quorum-store"))]
use crate::consensus_signature::LazyConsensusMultiSignature as LazyBatchMultiSignature;
#[cfg(not(feature = "pq-consensus-falcon-bls-quorum-store"))]
pub use crate::consensus_signature::{
    ConsensusSignature as BatchSignature, LazyConsensusSignature as LazyBatchSignature,
};
#[cfg(feature = "pq-consensus-falcon-bls-quorum-store")]
use crate::lazy_bls::LazyBlsSignature as LazyBatchMultiSignature;
#[cfg(feature = "pq-consensus-falcon-bls-quorum-store")]
pub use crate::lazy_bls::LazyBlsSignature as LazyBatchSignature;
use crate::{
    aggregate_signature::AggregateSignature,
    ledger_info::{SignatureAggregator, SignatureWithStatus, VoteSignature},
    validator_signer::ValidatorSigner,
};
#[cfg(feature = "pq-consensus-falcon-bls-quorum-store")]
pub use aptos_crypto::bls12381::Signature as BatchSignature;
use aptos_crypto::{hash::CryptoHash, CryptoMaterialError};
use serde::Serialize;

pub type BatchSignatureWithStatus = SignatureWithStatus<LazyBatchSignature>;
pub type BatchAggregateSignature = AggregateSignature<LazyBatchMultiSignature>;
pub type BatchSignatureAggregator<T> = SignatureAggregator<T, LazyBatchSignature>;

pub fn sign_batch<T: Serialize + CryptoHash>(
    signer: &ValidatorSigner,
    message: &T,
) -> Result<BatchSignature, CryptoMaterialError> {
    #[cfg(not(feature = "pq-consensus-falcon-bls-quorum-store"))]
    {
        signer.sign(message)
    }
    #[cfg(feature = "pq-consensus-falcon-bls-quorum-store")]
    {
        signer.sign_bls(message)
    }
}

pub fn batch_signature_with_status(signature: &BatchSignature) -> BatchSignatureWithStatus {
    SignatureWithStatus::from_lazy_signature(LazyBatchSignature::from_signature(signature))
}

pub fn verify_batch_certificate<T: Serialize + CryptoHash>(
    verifier: &crate::validator_verifier::ValidatorVerifier,
    message: &T,
    certificate: &BatchAggregateSignature,
    check_super_majority: bool,
) -> Result<(), crate::validator_verifier::VerifyError> {
    LazyBatchSignature::verify_certificate(verifier, message, certificate, check_super_majority)
}

#[cfg(feature = "pq-consensus-falcon-bls-quorum-store")]
mod bls {
    use super::*;
    use crate::{
        account_address::AccountAddress,
        validator_verifier::{ValidatorVerifier, VerifyError},
    };
    use aptos_bitvec::BitVec;
    use aptos_crypto::{bls12381::PublicKey, Signature};

    impl VoteSignature for LazyBatchSignature {
        type Certificate = BatchAggregateSignature;

        fn verify<T: Serialize + CryptoHash>(
            &self,
            verifier: &ValidatorVerifier,
            author: AccountAddress,
            message: &T,
        ) -> Result<(), VerifyError> {
            let key = verifier
                .get_public_key(&author)
                .ok_or(VerifyError::UnknownAuthor)?;
            self.decompress()
                .map_err(|_| VerifyError::InvalidMultiSignature)?
                .verify(message, &key)
                .map_err(|_| VerifyError::InvalidMultiSignature)
        }

        fn aggregate<'a>(
            verifier: &ValidatorVerifier,
            signatures: impl Iterator<Item = (&'a AccountAddress, &'a Self)>,
        ) -> Result<Self::Certificate, VerifyError> {
            let mut bitmask = BitVec::with_num_bits(verifier.len() as u16);
            let signatures = signatures
                .map(|(author, sig)| {
                    let index = verifier
                        .address_to_validator_index()
                        .get(author)
                        .ok_or(VerifyError::UnknownAuthor)?;
                    bitmask.set(*index as u16);
                    sig.decompress()
                        .map_err(|_| VerifyError::FailedToAggregateSignature)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let aggregated = BatchSignature::aggregate(signatures)
                .map_err(|_| VerifyError::FailedToAggregateSignature)?;
            Ok(AggregateSignature::from_lazy(
                bitmask,
                LazyBatchSignature::from_signature(&aggregated),
            ))
        }

        fn verify_certificate<T: Serialize + CryptoHash>(
            verifier: &ValidatorVerifier,
            message: &T,
            certificate: &Self::Certificate,
            check_super_majority: bool,
        ) -> Result<(), VerifyError> {
            let bitmask = certificate.get_signers_bitvec();
            ValidatorVerifier::check_num_of_voters(verifier.len() as u16, bitmask)?;
            let validators = verifier.validator_infos();
            verifier.check_voting_power(
                bitmask.iter_ones().map(|index| &validators[index].address),
                check_super_majority,
            )?;
            #[cfg(any(test, feature = "fuzzing"))]
            if verifier.quorum_voting_power() == 0 {
                return Ok(());
            }
            let signature = certificate
                .sig()
                .as_ref()
                .ok_or(VerifyError::EmptySignature)?
                .decompress()
                .map_err(|_| VerifyError::InvalidMultiSignature)?;
            let public_key = PublicKey::aggregate(
                bitmask
                    .iter_ones()
                    .map(|index| validators[index].public_key())
                    .collect(),
            )
            .map_err(|_| VerifyError::FailedToAggregatePubKey)?;
            signature
                .verify(message, &public_key)
                .map_err(|_| VerifyError::InvalidMultiSignature)
        }
    }
}

#[cfg(all(test, feature = "pq-consensus-falcon-bls-quorum-store"))]
mod tests {
    use super::*;
    use crate::{
        consensus_signature::ConsensusSignature,
        ledger_info::SignatureWithStatus,
        quorum_store::BatchId,
        validator_verifier::{random_validator_verifier, VerifyError},
    };

    #[test]
    fn mixed_signatures_use_bls_for_batch_certificates_and_falcon_for_consensus() {
        let (signers, verifier) = random_validator_verifier(4, None, false);
        let message = BatchId::new_for_test(1);
        let mut batch_votes = BatchSignatureAggregator::new(message);
        let mut consensus_votes = SignatureAggregator::new(message);

        for signer in &signers[..3] {
            let batch_sig = sign_batch(signer, &message).unwrap();
            let batch_vote = batch_signature_with_status(&batch_sig);
            let consensus_sig = signer.sign(&message).unwrap();
            let consensus_vote = SignatureWithStatus::from(consensus_sig);
            assert_eq!(
                bcs::from_bytes::<Vec<u8>>(&bcs::to_bytes(&batch_vote).unwrap())
                    .unwrap()
                    .len(),
                BatchSignature::LENGTH,
            );
            assert!(
                bcs::from_bytes::<ConsensusSignature>(&bcs::to_bytes(&batch_vote).unwrap())
                    .is_err()
            );
            batch_votes.add_signature(signer.author(), &batch_vote);
            consensus_votes.add_signature(signer.author(), &consensus_vote);
        }

        let (_, batch_certificate) = batch_votes.aggregate_and_verify(&verifier).unwrap();
        let (_, consensus_certificate) = consensus_votes.aggregate_and_verify(&verifier).unwrap();
        assert_eq!(
            batch_certificate.get_signers_bitvec(),
            consensus_certificate.get_signers_bitvec()
        );
        assert_eq!(batch_certificate.get_num_voters(), 3);
        assert_eq!(
            consensus_certificate
                .sig()
                .as_ref()
                .unwrap()
                .signatures()
                .len(),
            3
        );
        let batch_wire = bcs::to_bytes(&batch_certificate).unwrap();
        assert!(bcs::from_bytes::<AggregateSignature>(&batch_wire).is_err());
        let batch_certificate = bcs::from_bytes(&batch_wire).unwrap();
        verify_batch_certificate(&verifier, &message, &batch_certificate, true).unwrap();
        assert!(verify_batch_certificate(
            &verifier,
            &BatchId::new_for_test(2),
            &batch_certificate,
            true
        )
        .is_err());
    }

    #[test]
    fn invalid_bls_receipt_is_dropped_and_quorum_can_recover() {
        let (signers, verifier) = random_validator_verifier(4, None, false);
        let batch = BatchId::new_for_test(1);
        let wrong_batch = BatchId::new_for_test(2);
        let mut votes = BatchSignatureAggregator::new(batch);

        for (index, signer) in signers.iter().enumerate() {
            let message = if index == 0 { &wrong_batch } else { &batch };
            let sig = sign_batch(signer, message).unwrap();
            votes.add_signature(signer.author(), &batch_signature_with_status(&sig));
            if index == 2 {
                assert!(matches!(
                    votes.aggregate_and_verify(&verifier),
                    Err(VerifyError::TooLittleVotingPower { .. })
                ));
                assert!(!votes.contains_voter(&signers[0].author()));
            }
        }
        let (_, certificate) = votes.aggregate_and_verify(&verifier).unwrap();
        assert_eq!(certificate.get_num_voters(), 3);
        verify_batch_certificate(&verifier, &batch, &certificate, true).unwrap();
    }
}
