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

In `petra_hybrid`, `0x63c5…` is the original classic Ed25519 account
address, while `0x5d34…` is the new 2-of-2 authentication key. See the
[reproducible cross-SDK vector](../../aptos-cli-common/src/account_key/tests/petra_hybrid_reference.mjs)
for the independently calculated addresses and derived public key. This tests
derivation and encoding, not import/export by a released Petra wallet.

## Inspect and sign a transaction offline

Inspect the exact BCS transaction before signing. Independently choose the
expected chain ID. Inspection requires no signing profile or network access:

```sh
aptos account sign-transaction --raw-transaction raw.bcs --expected-chain-id 2 --inspect-only
```

Review the sender, function and BCS arguments (no on-chain ABI is consulted),
script bytecode digest if applicable, multisig account, sequence number or nonce,
gas limit, gas price, and expiration. The displayed fee is a maximum, not a gas
estimate. Check scripts against a trusted digest. If the contents are hidden
(e.g. an encrypted executable or an on-chain multisig proposal without an
embedded payload), inspection identifies that fact and offline signing refuses it.

```sh
aptos account sign-transaction --profile multi_key --raw-transaction raw.bcs \
  --expected-chain-id 2 --output signed.bcs
```

Signing shows the same preview and asks for explicit confirmation in a terminal.
For non-interactive signing, additionally pass `--approve-raw-hash HEX` using
the full `raw_bcs_sha3_256` from an **independently reviewed** inspection. Do not
automatically hash and approve unknown input. A changed file cannot be signed
with the old approval. The transaction sender must match the profile's stored
address and enough local signers must be available. The command does not check
the on-chain authentication key, broadcast, or overwrite an existing output.

## Compatibility and command capabilities

Legacy profiles remain readable and writable without changing their key format.
`aptos config upgrade-profiles` opts in to the versioned local store; there is
no chain operation, no address change, and no key rotation. The original
`.aptos/config.yaml` or `config.yml` is left unchanged. Once activated,
`.aptos/profiles-v2.yaml` is authoritative. Older binaries can read their legacy
snapshot but cannot operate explicit profiles; their edits are not synchronized.
Do not use the legacy snapshot as a backup of newer keys. It can retain
plaintext private keys, including keys of profiles deleted from the v2 store.
When older CLI versions are no longer needed, explicitly run
`aptos config cleanup-legacy-snapshot`. It checks the tracked original bytes
and removes the entire unchanged snapshot after confirmation, not one key at a
time. Older CLIs then lose access to those profiles. Backups and other copies
are not erased; this is not secure erasure.

Legacy files with unknown hand-added fields are readable, but a write or
upgrade that would discard them is rejected. A malformed or unrecognized
individual profile does not prevent reading an unrelated valid profile; the
selected profile is validated before use. If a write would discard an invalid
entry, repair it or explicitly delete the affected profile(s) first. An invalid
whole YAML document, unsupported store version, or duplicate profile names
are not treated as an empty store. `authentication` and `signers` are reserved
prototype fields, even in an unversioned file; they are not ignored as generic
legacy metadata. Valid explicit entries are saved in v2, never downgraded to
classic signing. An explicit authentication profile must not
also contain legacy key fields. Migration writers must emit the canonical
explicit authentication and indexed signers rather than a mixed legacy/explicit
profile.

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
during a rotation. Separate hybrid migration, import, Petra integration, and
explicit signer export are future work.

## Recover a saved single-key rotation

If `rotate-key --save-to-profile` is interrupted or reports that the chain
committed but local completion was not confirmed, do not submit another
rotation. Keep the original account address, network, and the same new key
source. Before broadcasting, the CLI stages a recoverable journal containing
transaction hash, public authentication metadata, chain identity and target
profile name, not private keys. It checks the candidate store before submission.

```sh
aptos account recover-rotation --sender-account <original-address> \
  --url <same-network-fullnode-url> --new-private-key-file <same-new-key-file>
```

The recovery command only reads chain state and, for a verified committed
rotation whose account still uses the new key, completes local saving. If the
name is occupied by another profile, explicitly choose an unused
`--save-to-profile <new-name>`; it will not overwrite that profile. Pending or
uncertain outcomes retain the journal and must not be retried as rotations.
Use the original network with retained transaction history. Confirmed failed or
safely resolved expired rotations can be reconciled without supplying the new
key; they leave the local profile unchanged. If a subsequent unrelated rotation
changed the authentication key, normal recovery refuses to save. After verifying
the original committed receipt, `recover-rotation --retire-confirmed` explicitly
retires that superseded journal without modifying profiles or submitting a
transaction. This option does not clear unresolved/pending outcomes.
Directory flushes for power-loss durability are Unix-specific; Windows durability has not been validated.
The journal is for rotations that requested profile saving; the existing
`--skip-saving-profile` flow is stateless.

For the offline real-binary regression, run
`cargo test -p aptos --test profile_cli_compatibility`. The test creates a
disposable home and profile store, compiles a minimal Move package, validates
signed BCS envelopes and exercises a local simulation session. It does not
send transactions to a network.

This remains experimental until the full command matrix, including a local
network, is verified. Never fund these example profiles.
