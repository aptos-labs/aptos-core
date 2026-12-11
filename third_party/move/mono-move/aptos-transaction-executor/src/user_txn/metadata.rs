// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use aptos_types::transaction::{
    authenticator::AnySignature,
    user_transaction_context::{
        EntryFunctionPayload, MultisigPayload, TransactionIndexKind, UserTransactionContext,
    },
    AuxiliaryInfo, ReplayProtector, SessionId, SignedTransaction, TransactionExecutableRef,
    UserTxnLimitsRequest,
};
use move_core_types::account_address::AccountAddress;

/// The slice of transaction metadata need by the executor.
pub(crate) struct TxnMetadata {
    pub sender: AccountAddress,
    pub fee_payer: Option<AccountAddress>,
    pub secondary_signers: Vec<AccountAddress>,
    pub sender_auth_key: Option<Vec<u8>>,
    pub fee_payer_auth_key: Option<Vec<u8>>,
    pub secondary_auth_keys: Vec<Option<Vec<u8>>>,
    pub gas_unit_price: u64,
    pub max_gas_amount: u64,
    /// A request for higher execution and IO limits. The prologue checks the
    /// staking that backs it.
    pub txn_limits_request: Option<UserTxnLimitsRequest>,
    /// Size of the full signed transaction.
    pub transaction_size: u64,
    /// Whether any signer authenticates with a keyless signature (a gas
    /// surcharge applies).
    pub is_keyless: bool,
    /// Whether any signer authenticates with an SLH-DSA signature (a gas
    /// surcharge applies).
    pub is_slh_dsa: bool,
    /// Whether any signer authenticates with an ML-DSA-44 signature (a gas
    /// surcharge applies).
    pub is_ml_dsa_44: bool,
    pub expiration_timestamp_secs: u64,
    pub chain_id: u8,
    /// Whether the transaction carries an encrypted payload.
    pub is_encrypted_txn: bool,
    pub replay_protector: ReplayProtector,
    /// Seeds unique-address generation. Derived like the legacy VM's, from the
    /// payload session's id, so generated addresses match.
    pub txn_hash: [u8; 32],
    /// Hash of the executed script, or empty when the payload is not a script.
    pub script_hash: Vec<u8>,
    /// The payload session's counter, one term of
    /// `monotonically_increasing_number`; matches the legacy VM's.
    pub session_counter: u8,
    /// The transaction's index within its block and whether it comes from block
    /// execution or validation/simulation.
    pub transaction_index_kind: TransactionIndexKind,
    /// The entry function the transaction calls. Empty for a script, and for a
    /// multisig transaction, whose inner executable is reported through
    /// `multisig_payload` instead.
    pub entry_function_payload: Option<EntryFunctionPayload>,
    /// The multisig account the transaction runs as, with the inner executable.
    pub multisig_payload: Option<MultisigPayload>,
}

impl TxnMetadata {
    pub fn new(txn: &SignedTransaction, aux_info: &AuxiliaryInfo) -> Self {
        let transaction_index_kind = aux_info.transaction_index_kind();
        let script_hash = txn.payload().script_hash();
        let session_id = SessionId::txn(
            txn.sender(),
            txn.replay_protector(),
            script_hash.clone(),
            txn.expiration_timestamp_secs(),
        );
        let authenticator = txn.authenticator_ref();
        let extra_config = txn.payload().extra_config();
        let executable_payload = match txn.payload().executable_ref() {
            Ok(TransactionExecutableRef::EntryFunction(entry)) => {
                Some(entry.as_entry_function_payload())
            },
            Ok(TransactionExecutableRef::Script(_))
            | Ok(TransactionExecutableRef::Encrypted)
            | Ok(TransactionExecutableRef::Empty)
            | Err(_) => None,
        };
        // A multisig transaction's executable belongs to the multisig account,
        // so it is reported as the inner payload and not as the entry function.
        let (entry_function_payload, multisig_payload) = match txn.multisig_address() {
            Some(address) => (
                None,
                Some(MultisigPayload::new(address, executable_payload)),
            ),
            None => (executable_payload, None),
        };
        Self {
            sender: txn.sender(),
            fee_payer: authenticator.fee_payer_address(),
            secondary_signers: authenticator.secondary_signer_addresses(),
            sender_auth_key: authenticator
                .sender()
                .authentication_proof()
                .optional_auth_key(),
            fee_payer_auth_key: authenticator
                .fee_payer_signer()
                .and_then(|signer| signer.authentication_proof().optional_auth_key()),
            secondary_auth_keys: authenticator
                .secondary_signers()
                .iter()
                .map(|account_auth| account_auth.authentication_proof().optional_auth_key())
                .collect(),
            gas_unit_price: txn.gas_unit_price(),
            max_gas_amount: txn.max_gas_amount(),
            txn_limits_request: extra_config.txn_limits_request().cloned(),
            transaction_size: txn.txn_bytes_len() as u64,
            is_keyless: aptos_types::keyless::get_authenticators(txn)
                .map(|auths| !auths.is_empty())
                .unwrap_or(false),
            is_slh_dsa: authenticator
                .to_single_key_authenticators()
                .map(|auths| {
                    auths.iter().any(|auth| {
                        matches!(auth.signature(), AnySignature::SlhDsa_Sha2_128s { .. })
                    })
                })
                .unwrap_or(false),
            is_ml_dsa_44: authenticator
                .to_single_key_authenticators()
                .map(|auths| {
                    auths
                        .iter()
                        .any(|auth| matches!(auth.signature(), AnySignature::MlDsa44 { .. }))
                })
                .unwrap_or(false),
            expiration_timestamp_secs: txn.expiration_timestamp_secs(),
            chain_id: txn.chain_id().id(),
            is_encrypted_txn: txn.is_encrypted_txn(),
            replay_protector: txn.replay_protector(),
            txn_hash: session_id.txn_hash(),
            script_hash,
            session_counter: session_id.session_counter(),
            transaction_index_kind,
            entry_function_payload,
            multisig_payload,
        }
    }

    pub fn is_orderless(&self) -> bool {
        matches!(self.replay_protector, ReplayProtector::Nonce(_))
    }

    /// Builds the user transaction context used by some native functions.
    pub(crate) fn as_user_transaction_context(&self) -> UserTransactionContext {
        UserTransactionContext::new(
            self.sender,
            self.secondary_signers.clone(),
            self.fee_payer.unwrap_or(self.sender),
            self.max_gas_amount,
            self.gas_unit_price,
            self.chain_id,
            self.entry_function_payload.clone(),
            self.multisig_payload.clone(),
            self.transaction_index_kind,
            self.is_encrypted_txn,
            self.is_orderless(),
        )
    }
}
