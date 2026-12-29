# CLI hybrid post-quantum accounts (draft)

Status: **proposal for discussion**, not a specification of existing CLI behavior.

## Goals

- Keep existing Ed25519 profiles and default `aptos init` behavior working.
- Let users opt in to upgrading an existing account to a 2-of-2 Ed25519 + post-quantum (PQ) MultiKey account, keeping its address and profile name.
- Make the upgraded profile usable for transaction simulation and signing, and make failures recoverable without losing signing material.
- Design import and recovery with Petra interoperability in mind; agree on the contract with the wallet team before claiming interoperability.

[PR #21279](https://github.com/aptos-labs/aptos-core/pull/21279) adds PQ **SingleKey** CLI support. This proposal builds on that work; its types, command behavior, and merge status may change. MultiKey is distinct from both SingleKey and legacy MultiEd25519. The examples and field names below are illustrative.

## Account and profile model

A profile needs to describe three separate things:

1. The account address, which remains the sender address across a key rotation.
2. The authentication configuration: its scheme and, for MultiKey, the complete ordered public-key list and threshold.
3. The locally available signing material and its source. Initially support the two local keys needed for a 2-of-2 account; do not promise partial signing or hardware-wallet support in this milestone.

Preserve existing Ed25519 profile parsing and behavior, and reuse the SingleKey representation agreed in #21279. Introduce an explicit MultiKey representation instead of inferring the authentication scheme from a list of private keys. Reject conflicting legacy and new authentication fields rather than silently selecting one. Validate the threshold, public-key count and ordering, and correspondence of each available private key to its public key. Never expose private material in debug output, errors, summaries, or transaction results.

Illustrative upgraded profile:

```yaml
profiles:
  default:
    account: "0xEXISTING_ACCOUNT_ADDRESS"
    network: testnet
    rest_url: "https://example.invalid"
    authentication:
      type: multi_key
      threshold: 2
      keys:
        - public_key: "ed25519-pub-0x..."
          private_key: "ed25519-priv-0x..."
        - public_key: "slh-dsa-sha2-128s-pub-0x..."
          private_key: "slh-dsa-sha2-128s-priv-0x..."
```

The ordering must survive every read and write. The full public-key set must be represented even if a future signer holds only some private keys. Do not recompute the account address from the current key after rotation. A file holding private keys is sensitive and must not be presented as secure storage merely because it is a CLI profile.

### Compatibility contract

- New CLI versions read old profiles without mandatory migration, and preserve existing Ed25519 and #21279 SingleKey behavior. Unrelated profiles and settings must survive saves.
- Default `aptos init` and ordinary commands must not silently rotate an account or change its authentication scheme.
- Test actual old CLI binaries against a configuration containing a new profile, both for reading and for saving unrelated changes. A deserializer that ignores unknown fields may erase them on write; if so, an old CLI must not be allowed to silently destroy the only usable configuration. Choose a storage layout or a documented mitigation based on those tests before finalizing the format.
- An old CLI that cannot sign MultiKey transactions will not be able to operate the upgraded account, even if it can parse the file. Explain this and client compatibility before the user confirms the rotation. Preserving an old profile backup does not make the old key alone a valid signer after a 2-of-2 rotation.

## Explicit upgrade and recovery

Proposed command: `aptos account upgrade-to-post-quantum --profile default`. The command is opt-in and updates the selected profile in place after successful rotation. It must not create a second permanent profile by default.

The chain update and the local file update are not one atomic operation. Losing the PQ key after a 2-of-2 rotation can prevent access to the account. Treat durable preparation and recovery as part of the feature, not as an optional follow-up.

1. Load the selected profile, preserve the account address, check that its current signer controls that account, and check network and authentication-scheme prerequisites. Fail closed on unknown prerequisites. Handle concurrent rotations and unsupported account states explicitly.
2. Obtain the PQ key according to an agreed key-generation or derivation and recovery contract. Construct and validate the complete target MultiKey and target authentication key. Do not assume Petra can recover it until that contract has been agreed and tested.
3. Before submitting any transaction, create a recovery record containing **all signing material needed after rotation**, the ordered public keys and threshold, original account address, network identity, current and target authentication keys, and enough information to identify and reconcile the operation. Preserve the original profile as a separate backup. Never overwrite an existing recovery record silently.
4. Write the record with restrictive permissions, durably flush it and relevant directory metadata where supported, reopen it, and validate the recovered keys and target authentication key. Abort without submitting if persistence or validation fails. Protect the record as a secret; make no guarantees beyond those the platform and filesystem can provide. Tell the user how to make and protect an independent backup and obtain explicit confirmation before proceeding.
5. Show the account, network, target scheme, compatibility consequences, and recovery location; obtain confirmation. Submit the rotation and retain enough transaction information to investigate ambiguous submission or timeout. Do not automatically resubmit an uncertain transaction without reconciling its status and current chain state.
6. After confirming that the chain uses the expected target authentication key, update the selected profile while preserving unrelated settings. Use a same-directory temporary file, restrictive permissions, flush and atomic replacement where supported; check for concurrent config modifications instead of silently overwriting them. Reopen and validate the resulting profile. Do not claim completion until verification succeeds.
7. Keep the recovery record and original backup after success until the user has verified access and consciously handles them. Clearly explain that both are sensitive. Define an explicit cleanup workflow rather than silently deleting the only recoverable copy.

An `upgrade-to-post-quantum --resume` mode or a separate recovery command is a design option, not a finalized interface. Recovery must check the network, account, current on-chain authentication key, and transaction status before acting:

| Observed state | Action |
| --- | --- |
| Preparation failed before submission | Leave the original profile and chain untouched; report the failure. |
| Rotation definitively failed and chain still has the original authentication key | Keep the original profile; retain or explicitly dispose of recovery material according to the user's choice. |
| Submission outcome is unknown, chain cannot be read, or state is inconsistent | Preserve all files; report uncertainty and retry reconciliation later. Do not overwrite the profile or blindly resubmit. |
| Chain has the expected target authentication key, but local update failed or was interrupted | Validate the recovery record and complete the profile update, without another rotation. |
| Chain has an unexpected authentication key or network/account identity differs | Stop and preserve all material; require investigation. |

An old-key backup is useful recovery material but is not sufficient to sign after the hybrid rotation. Recovery must preserve both components or an explicitly agreed way to reconstruct them. Never log secret keys or put them in command history, transaction metadata, or PR/test output.

## `aptos init` and interoperability

Keep the existing default init flow unchanged. Add an explicit import path for an existing supported MultiKey account after the profile and signing primitives exist. Import takes the original account address and enough information to reconstruct the complete ordered public-key set, threshold, and local signing material. Prefer interactive or file-based secret input over command-line secrets.

When online, compare the reconstructed authentication key with the account's current on-chain authentication key before treating the profile as usable. Fail on mismatch or lookup errors; do not treat an unverified rotated account as a new account or silently fund a newly derived address. Decide separately whether an explicit offline/unverified import mode is needed, and label it accordingly. Some account states and network/framework versions may need additional checks.

New hybrid account creation can follow import. Set defaults only after Petra and CLI agree on algorithm choice, key ordering, derivation or generation, address handling, backup, and recovery. Verify the contract with shared test vectors and both import directions, rather than assuming that support for the same signature algorithms provides interoperability. Neither init nor routine profile loading should rotate an existing account.

## Proposed implementation sequence

1. Agree with #21279's author on account/signer interfaces and compatibility tests; use its current branch as the base for a stacked PR or start after it merges.
2. Add the MultiKey profile model and local 2-of-2 signing, including simulation and gas-estimation paths. Exercise old and new profile formats and old-binary read/write behavior. Do not expose an upgrade command before the resulting account is usable.
3. Add explicit MultiKey import and chain-state validation. Integrate shared Petra fixtures once the contract is agreed.
4. Add durable preparation, backup, reconciliation, and recovery, then the opt-in in-place upgrade command. Confirm ownership with the current PQ CLI work to avoid duplicating migration work.
5. Add new hybrid account creation and further key sources only after the associated wallet and recovery behavior is agreed.

## Acceptance tests

- Legacy Ed25519 and PQ SingleKey profiles round-trip and continue to sign; unrelated profiles survive saves. Run old CLI binaries against new configuration and test destructive write-back behavior.
- A hybrid profile preserves key order and threshold; malformed, conflicting, missing-key, and mismatched-key inputs fail before transaction submission. Summaries and errors contain no secrets.
- On a supported local network, import an existing 2-of-2 account, simulate and submit a transaction, and verify the intended sender and on-chain authenticator. Cover the real gas-estimation path as well as normal submission.
- Upgrade an existing Ed25519 account, keep the profile name and account address, and successfully submit a subsequent hybrid-signed transaction. Test disabled features and unsupported network/account states without rotating.
- Inject failures before and after recovery-file persistence, transaction submission, chain confirmation, and each local write/rename; restart and reconcile. Include unknown transaction outcomes, stale or conflicting chain state, concurrent config changes, malformed records, and wrong-network records. Verify no path destroys the last recoverable signing material or silently claims success.
- After agreeing the Petra contract, test deterministic interoperability fixtures and recovery/import in both directions. Test supported filesystem durability and permission behavior on each supported platform.

## Decisions needed

- Profile representation and compatibility with existing CLI binaries, including their write-back behavior.
- Initial PQ algorithm(s), key order, key-generation/derivation and backup contract with Petra.
- Recovery record location, secret protection, durability guarantees on supported platforms, cleanup policy, and recovery command UX.
- Whether the network/framework and account state support the chosen rotation path; ownership and sequencing relative to #21279.
- Which migration warnings and explicit confirmations apply in interactive and non-interactive usage.
