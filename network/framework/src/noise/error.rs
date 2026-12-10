// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::application;
use aptos_crypto::noise::NoiseError;
use aptos_short_hex_str::ShortHexStr;
use aptos_types::PeerId;
use std::io;
use thiserror::Error;

/// Different errors than can be raised when negotiating a Noise handshake.
#[derive(Debug, Error)]
pub enum NoiseHandshakeError {
    #[error("noise client: MUST_FIX: missing remote server's public key when dialing")]
    MissingServerPublicKey,

    #[error("noise client: MUST_FIX: error building handshake init message: {0}")]
    BuildClientHandshakeMessageFailed(NoiseError),

    #[error("noise client: error sending client handshake init message: {0}")]
    ClientWriteFailed(io::Error),

    #[error(
        "noise client: error reading server handshake response message, server \
         probably rejected our handshake message: {0}"
    )]
    ClientReadFailed(io::Error),

    #[error("noise client: error flushing socket after writing: {0}")]
    ClientFlushFailed(io::Error),

    #[error("noise client: error finalizing secure connection: {0}")]
    ClientFinalizeFailed(NoiseError),

    #[error("noise server: error reading client handshake init message: {0}")]
    ServerReadFailed(io::Error),

    #[error("noise server: client peer id is malformed: {0}")]
    InvalidClientPeerId(String),

    #[error("noise server: detected self-dial: we're trying to connect to ourselves")]
    SelfDialDetected,

    #[error(
        "noise server: client {0}: client is expecting us to have a different \
         public key. Expected: {1}, Actual: {2}"
    )]
    ClientExpectingDifferentPubkey(ShortHexStr, String, String),

    #[error("noise server: client {0}: error parsing handshake init message: {1}")]
    ServerParseClient(ShortHexStr, NoiseError),

    #[error(
        "noise server: client {0}: known client peer id connecting to us with \
         unauthenticated public key: {1}"
    )]
    UnauthenticatedClientPubkey(ShortHexStr, String),

    #[error("noise server: client {0}: client connecting with unauthenticated peer id: {1}")]
    UnauthenticatedClient(ShortHexStr, PeerId),

    #[error(
        "noise server: client {0}: client's self-reported peer id and pubkey-derived peer \
         id don't match: self-reported: {1}, derived: {2}"
    )]
    ClientPeerIdMismatch(ShortHexStr, PeerId, PeerId),

    #[error("noise server: client {0}: handshake message is missing the anti-replay timestamp")]
    MissingAntiReplayTimestamp(ShortHexStr),

    #[error(
        "noise server: client {0}: detected a replayed handshake message, we've \
         seen this timestamp before: {1}"
    )]
    ServerReplayDetected(ShortHexStr, u64),

    #[error("noise server: client {0}: error building handshake response message: {1}")]
    BuildServerHandshakeMessageFailed(ShortHexStr, NoiseError),

    #[error("noise server: client {0}: error sending server handshake response message: {1}")]
    ServerWriteFailed(ShortHexStr, io::Error),

    #[error(
        "noise server: client {0}: classical X25519 handshake rejected by RequireHybrid policy"
    )]
    ClassicalHandshakeRejected(ShortHexStr),

    #[error("noise: unsupported or disabled PQ cipher suite id {0}")]
    UnsupportedPqSuite(u16),

    #[error("noise: invalid PQ wire header: {0}")]
    InvalidPqHeader(String),

    #[error("noise server: client {0}: PQ public key is not in trusted peer set")]
    UnauthenticatedClientPqPubkey(ShortHexStr),

    #[error("noise: missing required PQ key for peer {0}")]
    PqKeyMissing(ShortHexStr),

    #[error("noise server: client expecting different PQ responder key id")]
    PqKeyIdMismatch,

    #[error("noise: PQ handshake policy violation: {0}")]
    PqPolicyViolation(String),

    #[error("unexpected error encountered: {0}")]
    UnexpectedError(String),
}

impl NoiseHandshakeError {
    /// Errors that are either clear bugs or indicate some security issue. Should
    /// immediately alert an engineer if we hit one of these errors.
    pub fn should_security_log(&self) -> bool {
        use NoiseHandshakeError::*;
        matches!(
            self,
            ServerReplayDetected(_, _)
                | ClassicalHandshakeRejected(_)
                | UnsupportedPqSuite(_)
                | InvalidPqHeader(_)
                | UnauthenticatedClientPqPubkey(_)
                | PqKeyIdMismatch
        )
    }
}

impl From<application::error::Error> for NoiseHandshakeError {
    fn from(error: application::error::Error) -> Self {
        NoiseHandshakeError::UnexpectedError(error.to_string())
    }
}
