// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

/// A collection of constants and default values for configuring various network components.

// NB: Almost all of these values are educated guesses, and not determined using any empirical
// data. If you run into a limit and believe that it is unreasonably tight, please submit a PR
// with your use-case. If you do change a value, please add a comment linking to the PR which
// advocated the change.
/// The timeout for any inbound RPC call before it's cut off
pub const INBOUND_RPC_TIMEOUT_MS: u64 = 10_000;
/// Limit on concurrent Outbound RPC requests before backpressure is applied
pub const MAX_CONCURRENT_OUTBOUND_RPCS: u32 = 100;
/// Limit on concurrent Inbound RPC requests before backpressure is applied
pub const MAX_CONCURRENT_INBOUND_RPCS: u32 = 100;
/// Limit on concurrent pending inbound connection upgrades (e.g. Noise
/// handshakes). Accepted sockets beyond this limit are dropped before the
/// handshake starts, so a dial flood cannot spawn unbounded upgrade futures.
/// This is intentionally well above the default limit on established inbound
/// connections to tolerate legitimate reconnect bursts.
pub const MAX_PENDING_INBOUND_CONNECTIONS: usize = 256;
/// Minimum interval between inbound/inbound connection replacements for the
/// same PeerId. A duplicate inbound connection arriving within this window
/// after a replacement is rejected and the existing connection is kept,
/// bounding handshake/teardown churn from a peer dialing repeatedly with the
/// same PeerId. The first replacement (e.g. a legitimate reconnect) is not
/// delayed.
pub const INBOUND_CONNECTION_REPLACEMENT_COOLDOWN: std::time::Duration =
    std::time::Duration::from_secs(5);

// These are only used in tests
// TODO: Fix this so the tests and the defaults in config are the same
pub const NETWORK_CHANNEL_SIZE: usize = 1024;
pub const MAX_FRAME_SIZE: usize = 4 * 1024 * 1024; /* 4 MiB */
pub const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024; /* 64 MiB */
pub const MAX_CONCURRENT_NETWORK_NOTIFS: usize = 100;
