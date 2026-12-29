# Account profile examples (experimental)

See the [complete example config](../../aptos-cli-common/src/account_key/tests/profile_examples.yaml).
It contains a legacy profile, the four authentication schemes, and a partially
held MultiEd25519 account. A unit test parses, validates, and round-trips it.
Its private keys are public test vectors and its account addresses are
placeholders: **never fund or use them**.

The profile name is the key under `profiles`; `account` is the existing account
address, not a value that should be recomputed after rotation. `authentication`
describes the on-chain scheme and public keys. `signers` describes only the
keys available locally: each `public_key_index` points into the ordered public
key list, or is `0` for a single-key scheme. A 2-of-2 profile can therefore list
both public keys while listing only one local signer. A profile with no signers
is representable; neither can submit unless the available supported signers satisfy the threshold.

Legacy Ed25519 and SingleKey<Ed25519> are distinct schemes, as are
MultiEd25519 and MultiKey. Public-key order and threshold are significant.
Local private keys in these examples are stored as plaintext in the profile;
this does not provide encrypted secret storage.

The offline command `aptos account sign-transaction --profile multi_key
--raw-transaction raw.bcs --expected-chain-id 2 --output signed.bcs` reads a BCS `RawTransaction`
and writes a BCS `SignedTransaction`. It verifies that the transaction sender
matches the profile, checks the caller-supplied expected chain ID,
and requires enough matching local keys. It does not check
the on-chain authentication key or submit the transaction. To use the example,
the raw transaction sender must match its placeholder account address.

## Compatibility and command capabilities

Legacy profiles remain readable and writable without changing their key format.
`aptos config upgrade-profiles` opts in to the versioned local store; there is
no chain operation, no address change, and no key rotation. The original
`.aptos/config.yaml` or `config.yml` is left unchanged. Once activated,
`.aptos/profiles-v2.yaml` is authoritative. Older binaries can read their legacy
snapshot but cannot operate explicit profiles; their edits are not synchronized.
Do not use the legacy snapshot as a backup of newer keys. Legacy files with
unknown hand-added fields are rejected rather than silently discarded; only
the documented profile schema is supported. An explicit authentication profile
must not also contain legacy key fields. Migration writers must emit the
canonical explicit authentication and indexed signers rather than a mixed
legacy/explicit profile.

Address-only commands and Move named-address aliases use the stored address,
including after a key rotation. The ordinary transaction and Move remote
submission and simulation paths now prepare one scheme-aware signer selection
before estimating gas. The public-key order, threshold and participating
indices are identical for simulation and signing. Remote transactions also
verify explicit authentication against the fetched account authentication key.
An explicit sender or private-key override cannot silently replace a named
explicit profile. Legacy sender overrides and raw key + URL remain supported.

Locally signable Ed25519, Secp256k1, SLH-DSA-SHA2-128s and ML-DSA-44 keys
can participate under their supported schemes. Legacy single-key Ledger
submission remains on the hardware flow; local signing does not prompt Ledger.
Explicit Ledger, external signing, Keyless and WebAuthn login/signing are not
implemented. Their public identities may be stored and used for an address-only
command or as unselected keys of a quorum with enough supported signers.
Abstract and derivable-abstract authentication are reserved for later design.

`rotate-key` and `show-private-key` remain legacy-specific, and
`aptos init` must not overwrite an explicit profile. These boundaries avoid
silently exporting one key of a multi-key account or losing authentication
during a rotation. The separate migration, import/recovery, Petra integration,
and explicit signer export are future work.

For the offline real-binary regression, run
`cargo test -p aptos --test profile_cli_compatibility`. The test creates a
disposable home and profile store, compiles a minimal Move package, validates
signed BCS envelopes and exercises a local simulation session. It does not
send transactions to a network.

This remains experimental until the full command matrix, including a local
network, is verified. Never fund these example profiles.
