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
is representable; neither case means the CLI can already submit its transactions.

Legacy Ed25519 and SingleKey<Ed25519> are distinct schemes, as are
MultiEd25519 and MultiKey. Public-key order and threshold are significant.
Local private keys in these examples are stored as plaintext in the profile;
this does not provide encrypted secret storage.

The offline command `aptos account sign-transaction --profile multi_key
--raw-transaction raw.bcs --output signed.bcs` reads a BCS `RawTransaction`
and writes a BCS `SignedTransaction`. It verifies that the transaction sender
matches the profile, and requires enough matching local keys. It does not check
the on-chain authentication key or submit the transaction. To use the example,
the raw transaction sender must match its placeholder account address.

This PR does **not** yet connect the new format to normal CLI transaction
submission, import, migration, or recovery. Behavior when an older CLI reads or
writes the new format is unresolved. These examples are a review aid, not a
format to deploy for real accounts.
