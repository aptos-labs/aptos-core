# Account profile examples (experimental)

See the [complete example config](../../aptos-cli-common/src/account_key/tests/profile_examples.yaml).
It contains a legacy profile, the four authentication schemes, a partially
held MultiEd25519 account, and the profile that `aptos account pq-migrate`
leaves. A unit test parses, validates, and round-trips it.
Its private keys are public test vectors and its account addresses are
placeholders: **never fund or use them**.

The profile name is the key under `profiles`; `account` is the existing account
address, not a value that should be recomputed after rotation. `authentication`
describes the on-chain scheme and public keys. `signers` describes only the
keys available locally: each `public_key_index` points into the ordered public
key list, or is `0` for a single-key scheme. A 2-of-2 profile can therefore list
both public keys while listing only one local signer. A profile with no signers
is representable; neither case means the CLI can already submit its transactions.

The legacy `private_key` and `public_key` fields may stay next to
`authentication` if their key is one of its public keys and no signer is bound
to that key's index. The legacy `private_key` then signs for that index, as in
the `pq_migrated` example, which keeps the Ed25519 key where an older CLI reads
it. A Ledger `derivation_path` cannot be combined with `authentication`.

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

The CLI submits and simulates transactions for `ed25519`, post-quantum
`single_key`, and `multi_key` profiles whose local keys meet the threshold.
An older CLI ignores unknown fields but requires `public_key` and `account` in
every profile, so it cannot load this file, whose explicit profiles have no
`public_key`. It loads a file whose profiles are legacy or like `pq_migrated`,
and reads only their legacy fields: it signs for `pq_migrated` with the Ed25519
key alone, which the chain rejects, and drops `authentication` and `signers` if
it rewrites the file. These examples are a review aid, not a format to deploy for
real accounts.
