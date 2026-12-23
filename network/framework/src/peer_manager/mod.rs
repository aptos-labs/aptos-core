// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The PeerManager module is responsible for establishing connections between Peers and for
//! opening/receiving new substreams on those connections.
//!
//! ## Implementation
//!
//! The PeerManager is implemented as a number of actors:
//!  * A main event loop actor which is responsible for handling requests and sending
//!  notification about new/lost Peers to the rest of the network stack.
//!  * An actor responsible for dialing and listening for new connections.
use crate::{
    constants,
    counters::{self},
    logging::*,
    peer::{rate_limiter::InboundMessageRateLimiter, DisconnectReason, Peer, PeerRequest},
    transport::{
        Connection, ConnectionId, ConnectionMetadata, TSocket as TransportTSocket,
        TRANSPORT_TIMEOUT,
    },
    ProtocolId,
};
use aptos_channels::{self, aptos_channel, message_queues::QueueStyle};
use aptos_config::{
    config::{AccessControlPolicy, RateLimitConfig},
    network_id::{NetworkContext, PeerNetworkId},
};
use aptos_logger::prelude::*;
use aptos_netcore::transport::{ConnectionOrigin, Transport};
use aptos_short_hex_str::AsShortHexStr;
use aptos_time_service::{TimeService, TimeServiceTrait};
use aptos_types::{network_address::NetworkAddress, PeerId};
use futures::{
    channel::oneshot,
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sink::SinkExt,
    stream::StreamExt,
};
use rand::{rngs::OsRng, seq::SliceRandom};
use std::{
    collections::{hash_map::Entry, HashMap},
    marker::PhantomData,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

pub mod builder;
pub mod conn_notifs_channel;
mod error;
mod senders;
#[cfg(test)]
mod tests;
mod transport;
mod types;

pub use self::error::PeerManagerError;
use crate::{
    application::{error::Error, storage::PeersAndMetadata},
    peer_manager::transport::{TransportHandler, TransportRequest},
    protocols::network::{ReceivedMessage, SerializedRequest},
};
use aptos_config::config::PeerRole;
use aptos_types::account_address::AccountAddress;
pub use senders::*;
pub use types::*;

/// Responsible for handling and maintaining connections to other Peers
pub struct PeerManager<TTransport, TSocket>
where
    TTransport: Transport,
    TSocket: AsyncRead + AsyncWrite,
{
    network_context: NetworkContext,
    /// A handle to a tokio executor.
    executor: Handle,
    /// A handle to a time service for easily mocking time-related operations.
    time_service: TimeService,
    /// Address to listen on for incoming connections.
    listen_addr: NetworkAddress,
    /// Connection Listener, listening on `listen_addr`
    transport_handler: Option<TransportHandler<TTransport, TSocket>>,
    /// Map from PeerId to corresponding Peer object.
    active_peers: HashMap<
        PeerId,
        (
            ConnectionMetadata,
            aptos_channel::Sender<ProtocolId, PeerRequest>,
        ),
    >,
    /// Shared metadata storage about trusted peers and metadata
    peers_and_metadata: Arc<PeersAndMetadata>,
    /// Channel to receive requests from other actors.
    requests_rx: aptos_channel::Receiver<(PeerId, ProtocolId), PeerManagerRequest>,
    /// Upstream handlers for RPC and DirectSend protocols. The handlers are promised fair delivery
    /// of messages across (PeerId, ProtocolId).
    upstream_handlers:
        Arc<HashMap<ProtocolId, aptos_channel::Sender<(PeerId, ProtocolId), ReceivedMessage>>>,
    /// Channels to send NewPeer/LostPeer notifications to.
    connection_event_handlers: Vec<conn_notifs_channel::Sender>,
    /// Channel used to send Dial requests to the ConnectionHandler actor
    transport_reqs_tx: aptos_channels::Sender<TransportRequest>,
    /// Sender for connection events.
    transport_notifs_tx: aptos_channels::Sender<TransportNotification<TSocket>>,
    /// Receiver for connection requests.
    connection_reqs_rx: aptos_channel::Receiver<PeerId, ConnectionRequest>,
    /// Receiver for connection events.
    transport_notifs_rx: aptos_channels::Receiver<TransportNotification<TSocket>>,
    /// A map of outstanding disconnect requests.
    outstanding_disconnect_requests:
        HashMap<ConnectionId, oneshot::Sender<Result<(), PeerManagerError>>>,
    /// Pin the transport type corresponding to this PeerManager instance
    phantom_transport: PhantomData<TTransport>,
    /// Size of channels between different actors.
    channel_size: usize,
    /// Max network frame size
    max_frame_size: usize,
    /// Max network message size
    max_message_size: usize,
    /// Inbound connection limit separate of outbound connections
    inbound_connection_limit: usize,
    /// Access control policy for peer connections
    access_control_policy: Option<Arc<AccessControlPolicy>>,
    /// Priority inbound peers that can bypass inbound connection
    /// limits (by evicting lower-priority connections).
    priority_inbound_peers: Vec<PeerId>,
    /// Rate limiting configuration for inbound network traffic per peer
    inbound_rate_limit_config: Option<RateLimitConfig>,
    /// Last time an inbound connection replaced an existing inbound
    /// connection for a PeerId. Used to cool down rapid duplicate inbound
    /// dials (see `constants::INBOUND_CONNECTION_REPLACEMENT_COOLDOWN`).
    /// Entries are retained past disconnect until they expire so cycling a
    /// connection cannot reset the cooldown, and are pruned opportunistically
    /// to keep the map bounded.
    last_inbound_replacement_times: HashMap<PeerId, Instant>,
}

impl<TTransport, TSocket> PeerManager<TTransport, TSocket>
where
    TTransport: Transport<Output = Connection<TSocket>> + Send + 'static,
    TSocket: TransportTSocket,
{
    /// Construct a new PeerManager actor
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        executor: Handle,
        time_service: TimeService,
        transport: TTransport,
        network_context: NetworkContext,
        listen_addr: NetworkAddress,
        peers_and_metadata: Arc<PeersAndMetadata>,
        requests_rx: aptos_channel::Receiver<(PeerId, ProtocolId), PeerManagerRequest>,
        connection_reqs_rx: aptos_channel::Receiver<PeerId, ConnectionRequest>,
        upstream_handlers: HashMap<
            ProtocolId,
            aptos_channel::Sender<(PeerId, ProtocolId), ReceivedMessage>,
        >,
        connection_event_handlers: Vec<conn_notifs_channel::Sender>,
        channel_size: usize,
        max_frame_size: usize,
        max_message_size: usize,
        inbound_connection_limit: usize,
        access_control_policy: Option<Arc<AccessControlPolicy>>,
        priority_inbound_peers: Vec<PeerId>,
        inbound_rate_limit_config: Option<RateLimitConfig>,
    ) -> Self {
        let (transport_notifs_tx, transport_notifs_rx) = aptos_channels::new(
            channel_size,
            &counters::PENDING_CONNECTION_HANDLER_NOTIFICATIONS,
        );
        let (transport_reqs_tx, transport_reqs_rx) =
            aptos_channels::new(channel_size, &counters::PENDING_PEER_MANAGER_DIAL_REQUESTS);
        //TODO now that you can only listen on a socket inside of a tokio runtime we'll need to
        // rethink how we init the PeerManager so we don't have to do this funny thing.
        let transport_notifs_tx_clone = transport_notifs_tx.clone();
        let _guard = executor.enter();
        let (transport_handler, listen_addr) = TransportHandler::new(
            network_context,
            time_service.clone(),
            transport,
            listen_addr,
            transport_reqs_rx,
            transport_notifs_tx_clone,
        );

        Self {
            network_context,
            executor,
            time_service,
            listen_addr,
            transport_handler: Some(transport_handler),
            active_peers: HashMap::new(),
            peers_and_metadata,
            requests_rx,
            connection_reqs_rx,
            transport_reqs_tx,
            transport_notifs_tx,
            transport_notifs_rx,
            outstanding_disconnect_requests: HashMap::new(),
            phantom_transport: PhantomData,
            upstream_handlers: Arc::new(upstream_handlers),
            connection_event_handlers,
            channel_size,
            max_frame_size,
            max_message_size,
            inbound_connection_limit,
            access_control_policy,
            priority_inbound_peers,
            inbound_rate_limit_config,
            last_inbound_replacement_times: HashMap::new(),
        }
    }

    pub fn update_connected_peers_metrics(&self) {
        let total = self.active_peers.len();
        let inbound = self
            .active_peers
            .iter()
            .filter(|(_, (metadata, _))| metadata.origin == ConnectionOrigin::Inbound)
            .count();
        let outbound = total.saturating_sub(inbound);

        counters::connections(&self.network_context, ConnectionOrigin::Inbound).set(inbound as i64);
        counters::connections(&self.network_context, ConnectionOrigin::Outbound)
            .set(outbound as i64);
    }

    fn sample_connected_peers(&self) {
        // Sample final state at most once a minute, ensuring consistent ordering
        sample!(SampleRate::Duration(Duration::from_secs(60)), {
            let peers: Vec<_> = self
                .active_peers
                .values()
                .map(|(connection, _)| {
                    (
                        connection.remote_peer_id,
                        connection.addr.clone(),
                        connection.origin,
                    )
                })
                .collect();
            info!(
                NetworkSchema::new(&self.network_context),
                peers = ?peers,
                "Current connected peers"
            )
        });
    }

    /// Get the [`NetworkAddress`] we're listening for incoming connections on
    pub fn listen_addr(&self) -> &NetworkAddress {
        &self.listen_addr
    }

    /// Checks if a peer connection should be allowed based on the access control policy.
    /// Returns successfully if the peer is allowed, otherwise returns an error with the reason.
    fn check_peer_access_lists(&self, peer_id: &PeerId) -> Result<(), String> {
        // Check if the peer is allowed based on the access control policy
        if let Some(access_control_policy) = &self.access_control_policy {
            if !access_control_policy.is_peer_allowed(peer_id) {
                // Determine the error based on the policy type
                let error = match access_control_policy.as_ref() {
                    AccessControlPolicy::AllowList(_) => {
                        format!(
                            "Peer {} is not in the network allow list!",
                            peer_id.short_str()
                        )
                    },
                    AccessControlPolicy::BlockList(_) => {
                        format!("Peer {} is in the network block list!", peer_id.short_str())
                    },
                };
                return Err(error);
            }
        }

        // Otherwise, allow all peers by default
        Ok(())
    }

    /// Checks if a peer is in the priority inbound peers set
    fn is_priority_inbound_peer(&self, peer_id: &PeerId) -> bool {
        self.priority_inbound_peers.contains(peer_id)
    }

    /// Attempts to find a peer that can be evicted to make room for a priority peer.
    /// Returns the peer ID of the peer to evict, or none (if no suitable candidate exists).
    fn try_evict_peer_for_priority(&self) -> Option<PeerId> {
        // Find evictable peers (i.e., inbound connection, unknown role, non-priority)
        let evictable_peers: Vec<PeerId> = self
            .active_peers
            .iter()
            .filter(|(peer_id, (metadata, _))| {
                metadata.origin == ConnectionOrigin::Inbound
                    && metadata.role == PeerRole::Unknown
                    && !self.is_priority_inbound_peer(peer_id)
            })
            .map(|(peer_id, _)| *peer_id)
            .collect();

        // Randomly select one of the candidates
        evictable_peers.choose(&mut OsRng).copied()
    }

    /// Internal method to disconnect a peer by ID. This is the unified
    /// disconnect implementation used by both explicit disconnect requests
    /// and internal priority eviction logic.
    fn disconnect_peer_internal(
        &mut self,
        peer_id: PeerId,
        disconnect_reason: DisconnectReason,
        resp_tx: Option<oneshot::Sender<Result<(), PeerManagerError>>>,
    ) {
        // Update the connection disconnect metrics
        counters::update_network_connection_operation_metrics(
            &self.network_context,
            counters::DISCONNECT_LABEL.into(),
            disconnect_reason.get_label(),
        );

        // Send a close connection request to the peer, and drop the send
        // end of the peer request channel.
        if let Some((conn_metadata, sender)) = self.active_peers.remove(&peer_id) {
            let connection_id = conn_metadata.connection_id;
            self.remove_peer_from_metadata(conn_metadata.remote_peer_id, connection_id);

            // This triggers a disconnect
            drop(sender);

            // Add to outstanding disconnect requests if response tracking is needed
            if let Some(resp_tx) = resp_tx {
                self.outstanding_disconnect_requests
                    .insert(connection_id, resp_tx);
            }

            // Update metrics
            self.update_connected_peers_metrics();
        } else {
            info!(
                NetworkSchema::new(&self.network_context).remote_peer(&peer_id),
                "{} Connection with peer: {} was already closed",
                self.network_context,
                peer_id.short_str(),
            );

            // Send error response if tracking is enabled
            if let Some(resp_tx) = resp_tx {
                if let Err(err) = resp_tx.send(Err(PeerManagerError::NotConnected(peer_id))) {
                    info!(
                        NetworkSchema::new(&self.network_context),
                        error = ?err,
                        "{} Failed to notify that connection was already closed for peer {}: {:?}",
                        self.network_context,
                        peer_id,
                        err
                    );
                }
            }
        }
    }

    /// Disconnects a peer by ID for priority eviction
    fn disconnect_peer_for_priority_connection(&mut self, peer_id: PeerId) {
        // Use the internal disconnect method (but don't await any response)
        self.disconnect_peer_internal(peer_id, DisconnectReason::RequestedByPeerManager, None);

        info!(
            NetworkSchema::new(&self.network_context),
            peer_id = peer_id,
            "Disconnected peer for priority eviction"
        );

        // Update priority eviction metrics
        counters::update_priority_peer_evictions(&self.network_context);
    }

    /// Start listening on the set address and return a future which runs PeerManager
    pub async fn start(mut self) {
        // Start listening for connections.
        info!(
            NetworkSchema::new(&self.network_context),
            "Start listening for incoming connections on {}", self.listen_addr
        );
        self.start_connection_listener();
        loop {
            ::futures::select! {
                connection_event = self.transport_notifs_rx.select_next_some() => {
                    self.handle_connection_event(connection_event);
                }
                connection_request = self.connection_reqs_rx.select_next_some() => {
                    self.handle_outbound_connection_request(connection_request).await;
                }
                request = self.requests_rx.select_next_some() => {
                    self.handle_outbound_request(request).await;
                }
                complete => {
                    break;
                }
            }
        }

        warn!(
            NetworkSchema::new(&self.network_context),
            "PeerManager actor terminated"
        );
    }

    fn handle_connection_event(&mut self, event: TransportNotification<TSocket>) {
        trace!(
            NetworkSchema::new(&self.network_context),
            transport_notification = format!("{:?}", event),
            "{} TransportNotification::{:?}",
            self.network_context,
            event
        );
        self.sample_connected_peers();
        match event {
            TransportNotification::NewConnection(conn) => {
                self.handle_new_connection_event(conn);
            },
            TransportNotification::Disconnected(lost_conn_metadata, reason) => {
                // See: https://github.com/aptos-labs/aptos-core/issues/3128#issuecomment-605351504 for
                // detailed reasoning on `Disconnected` events should be handled correctly.
                info!(
                    NetworkSchema::new(&self.network_context)
                        .connection_metadata_with_address(&lost_conn_metadata),
                    disconnection_reason = reason,
                    "{} Connection {} closed due to {}",
                    self.network_context,
                    lost_conn_metadata,
                    reason
                );
                let peer_id = lost_conn_metadata.remote_peer_id;
                // If the active connection with the peer is lost, remove it from `active_peers`.
                if let Entry::Occupied(entry) = self.active_peers.entry(peer_id) {
                    let (conn_metadata, _) = entry.get();
                    let connection_id = conn_metadata.connection_id;
                    if connection_id == lost_conn_metadata.connection_id {
                        // We lost an active connection.
                        entry.remove();
                        self.remove_peer_from_metadata(peer_id, connection_id);
                    }
                }
                self.update_connected_peers_metrics();

                // If the connection was explicitly closed by an upstream client, send an ACK.
                if let Some(oneshot_tx) = self
                    .outstanding_disconnect_requests
                    .remove(&lost_conn_metadata.connection_id)
                {
                    // The client explicitly closed the connection and it should be notified.
                    if let Err(send_err) = oneshot_tx.send(Ok(())) {
                        info!(
                            NetworkSchema::new(&self.network_context),
                            error = ?send_err,
                            "{} Failed to notify upstream client of closed connection for peer {}: {:?}",
                            self.network_context,
                            peer_id,
                            send_err
                        );
                    }
                }

                // Notify upstream if there's still no active connection. This might be redundant,
                // but does not affect correctness.
                if !self.active_peers.contains_key(&peer_id) {
                    let notif = ConnectionNotification::LostPeer(
                        lost_conn_metadata,
                        self.network_context.network_id(),
                    );
                    self.send_conn_notification(peer_id, notif);
                }
            },
        }
    }

    /// Handles a new connection event
    fn handle_new_connection_event(&mut self, conn: Connection<TSocket>) {
        // Get the trusted peers
        let trusted_peers = match self
            .peers_and_metadata
            .get_trusted_peers(&self.network_context.network_id())
        {
            Ok(trusted_peers) => trusted_peers,
            Err(error) => {
                error!(
                    NetworkSchema::new(&self.network_context)
                        .connection_metadata_with_address(&conn.metadata),
                    "Failed to get trusted peers for network context: {:?}, error: {:?}",
                    self.network_context,
                    error
                );
                return;
            },
        };

        // Check the allow/block lists
        if let Err(error) = self.check_peer_access_lists(&conn.metadata.remote_peer_id) {
            warn!(
                NetworkSchema::new(&self.network_context)
                    .connection_metadata_with_address(&conn.metadata),
                "{} Connection rejected by allow/block list: {}", self.network_context, error
            );
            counters::connections_rejected(&self.network_context, conn.metadata.origin).inc();
            self.disconnect(conn);
            return;
        }

        // Verify that we have not reached the max connection limit for unknown inbound peers
        if conn.metadata.origin == ConnectionOrigin::Inbound {
            // Everything below here is meant for unknown peers only. The role comes from
            // the Noise handshake and if it's not `Unknown` then it is trusted.
            if conn.metadata.role == PeerRole::Unknown {
                // TODO: Keep track of somewhere else to not take this hit in case of DDoS
                // Count unknown inbound connections
                let unknown_inbound_conns = self
                    .active_peers
                    .iter()
                    .filter(|(peer_id, (metadata, _))| {
                        metadata.origin == ConnectionOrigin::Inbound
                            && trusted_peers
                                .get(peer_id)
                                .is_none_or(|peer| peer.role == PeerRole::Unknown)
                    })
                    .count();

                // Reject excessive inbound connections made by unknown peers
                // We control outbound connections with Connectivity manager before we even send them
                // and we must allow connections that already exist to pass through tie breaking.
                if !self
                    .active_peers
                    .contains_key(&conn.metadata.remote_peer_id)
                    && unknown_inbound_conns + 1 > self.inbound_connection_limit
                {
                    // Check if incoming peer is a priority peer
                    if self.is_priority_inbound_peer(&conn.metadata.remote_peer_id) {
                        // Try to evict a non-priority unknown peer
                        if let Some(peer_id_to_evict) = self.try_evict_peer_for_priority() {
                            info!(
                                NetworkSchema::new(&self.network_context)
                                    .connection_metadata_with_address(&conn.metadata),
                                "{} Evicting peer: {}, to make room for priority peer: {}!",
                                self.network_context,
                                peer_id_to_evict.short_str(),
                                conn.metadata.remote_peer_id.short_str(),
                            );

                            // Disconnect the peer
                            self.disconnect_peer_for_priority_connection(peer_id_to_evict);
                        } else {
                            // All slots taken by other priority peers
                            warn!(
                                NetworkSchema::new(&self.network_context)
                                    .connection_metadata_with_address(&conn.metadata),
                                "{} Cannot accept priority peer: {}. All slots occupied by priority peers!",
                                self.network_context,
                                conn.metadata.remote_peer_id.short_str()
                            );
                            counters::connections_rejected(
                                &self.network_context,
                                conn.metadata.origin,
                            )
                            .inc();
                            self.disconnect(conn);
                            return;
                        }
                    } else {
                        // Non-priority peer (reject the connection)
                        info!(
                            NetworkSchema::new(&self.network_context)
                                .connection_metadata_with_address(&conn.metadata),
                            "{} Connection rejected due to connection limit: {}",
                            self.network_context,
                            conn.metadata
                        );
                        counters::connections_rejected(&self.network_context, conn.metadata.origin)
                            .inc();
                        self.disconnect(conn);
                        return;
                    }
                }
            }
        }

        // Add the new peer and update the metric counters
        info!(
            NetworkSchema::new(&self.network_context)
                .connection_metadata_with_address(&conn.metadata),
            "{} New connection established: {}", self.network_context, conn.metadata
        );
        if let Err(error) = self.add_peer(conn) {
            warn!(
                NetworkSchema::new(&self.network_context),
                "Failed to add peer. Error: {:?}", error
            )
        }
        self.update_connected_peers_metrics();
    }

    fn remove_peer_from_metadata(&mut self, peer_id: AccountAddress, connection_id: ConnectionId) {
        let peer_network_id = PeerNetworkId::new(self.network_context.network_id(), peer_id);
        if let Err(error) = self
            .peers_and_metadata
            .remove_peer_metadata(peer_network_id, connection_id)
        {
            warn!(
                NetworkSchema::new(&self.network_context),
                "Failed to remove peer from peers and metadata. Peer: {:?}, error: {:?}",
                peer_network_id,
                error
            );
        }
    }

    async fn handle_outbound_connection_request(&mut self, request: ConnectionRequest) {
        trace!(
            NetworkSchema::new(&self.network_context),
            peer_manager_request = request,
            "{} PeerManagerRequest::{:?}",
            self.network_context,
            request
        );
        self.sample_connected_peers();
        match request {
            ConnectionRequest::DialPeer(requested_peer_id, addr, response_tx) => {
                // Only dial peers which we aren't already connected with
                if let Some((curr_connection, _)) = self.active_peers.get(&requested_peer_id) {
                    let error = PeerManagerError::AlreadyConnected(curr_connection.addr.clone());
                    debug!(
                        NetworkSchema::new(&self.network_context)
                            .connection_metadata_with_address(curr_connection),
                        "{} Already connected to Peer {} with connection {:?}. Not dialing address {}",
                        self.network_context,
                        requested_peer_id.short_str(),
                        curr_connection,
                        addr
                    );
                    if let Err(send_err) = response_tx.send(Err(error)) {
                        info!(
                            NetworkSchema::new(&self.network_context)
                                .remote_peer(&requested_peer_id),
                            "{} Failed to notify that peer is already connected for Peer {}: {:?}",
                            self.network_context,
                            requested_peer_id.short_str(),
                            send_err
                        );
                    }
                } else {
                    // Update the connection dial metrics
                    counters::update_network_connection_operation_metrics(
                        &self.network_context,
                        counters::DIAL_LABEL.into(),
                        counters::DIAL_PEER_LABEL.into(),
                    );

                    // Send a transport request to dial the peer
                    let request = TransportRequest::DialPeer(requested_peer_id, addr, response_tx);
                    self.transport_reqs_tx.send(request).await.unwrap();
                };
            },
            ConnectionRequest::DisconnectPeer(peer_id, disconnect_reason, resp_tx) => {
                self.disconnect_peer_internal(peer_id, disconnect_reason, Some(resp_tx));
            },
        }
    }

    /// Sends an outbound request for `RPC` or `DirectSend` to the peer
    async fn handle_outbound_request(&mut self, request: PeerManagerRequest) {
        trace!(
            NetworkSchema::new(&self.network_context),
            peer_manager_request = request,
            "{} PeerManagerRequest::{:?}",
            self.network_context,
            request
        );
        self.sample_connected_peers();
        let (peer_id, protocol_id, peer_request) = match request {
            PeerManagerRequest::SendDirectSend(peer_id, msg) => {
                (peer_id, msg.protocol_id(), PeerRequest::SendDirectSend(msg))
            },
            PeerManagerRequest::SendRpc(peer_id, req) => {
                (peer_id, req.protocol_id(), PeerRequest::SendRpc(req))
            },
        };

        if let Some((conn_metadata, sender)) = self.active_peers.get_mut(&peer_id) {
            if let Err(err) = sender.push(protocol_id, peer_request) {
                info!(
                    NetworkSchema::new(&self.network_context).connection_metadata(conn_metadata),
                    protocol_id = %protocol_id,
                    error = ?err,
                    "{} Failed to forward outbound message to downstream actor. Error: {:?}",
                    self.network_context, err
                );
            }
        } else {
            warn!(
                NetworkSchema::new(&self.network_context).remote_peer(&peer_id),
                protocol_id = %protocol_id,
                "{} Can't send message to peer.  Peer {} is currently not connected",
                self.network_context,
                peer_id.short_str()
            );
        }
    }

    fn start_connection_listener(&mut self) {
        let transport_handler = self
            .transport_handler
            .take()
            .expect("Transport handler already taken");
        self.executor.spawn(transport_handler.listen());
    }

    /// In the event two peers simultaneously dial each other we need to be able to do
    /// tie-breaking to determine which connection to keep and which to drop in a deterministic
    /// way. One simple way is to compare our local PeerId with that of the remote's PeerId and
    /// keep the connection where the peer with the greater PeerId is the dialer.
    ///
    /// Returns `true` if the existing connection should be dropped and `false` if the new
    /// connection should be dropped.
    fn simultaneous_dial_tie_breaking(
        own_peer_id: PeerId,
        remote_peer_id: PeerId,
        existing_origin: ConnectionOrigin,
        new_origin: ConnectionOrigin,
    ) -> bool {
        match (existing_origin, new_origin) {
            // If the remote dials while an existing connection is open, the older connection is
            // dropped.
            (ConnectionOrigin::Inbound, ConnectionOrigin::Inbound) => true,
            // We should never dial the same peer twice, but if we do drop the old connection
            (ConnectionOrigin::Outbound, ConnectionOrigin::Outbound) => true,
            (ConnectionOrigin::Inbound, ConnectionOrigin::Outbound) => remote_peer_id < own_peer_id,
            (ConnectionOrigin::Outbound, ConnectionOrigin::Inbound) => own_peer_id < remote_peer_id,
        }
    }

    /// Returns `true` if an inbound/inbound replacement for `peer_id`
    /// happened within the cooldown window ending at `now`. Expired entries
    /// are pruned opportunistically once the map grows large, keeping it
    /// bounded without scanning it on every duplicate dial.
    fn inbound_replacement_in_cooldown(&mut self, peer_id: PeerId, now: Instant) -> bool {
        const PRUNE_THRESHOLD: usize = 1024;
        if self.last_inbound_replacement_times.len() >= PRUNE_THRESHOLD {
            self.last_inbound_replacement_times
                .retain(|_, replaced_at| {
                    now.saturating_duration_since(*replaced_at)
                        < constants::INBOUND_CONNECTION_REPLACEMENT_COOLDOWN
                });
        }
        self.last_inbound_replacement_times
            .get(&peer_id)
            .is_some_and(|replaced_at| {
                now.saturating_duration_since(*replaced_at)
                    < constants::INBOUND_CONNECTION_REPLACEMENT_COOLDOWN
            })
    }

    fn disconnect(&mut self, connection: Connection<TSocket>) {
        let network_context = self.network_context;
        let time_service = self.time_service.clone();

        // Close connection, and drop it
        let drop_fut = async move {
            let mut connection = connection;
            let peer_id = connection.metadata.remote_peer_id;
            if let Err(e) = time_service
                .timeout(TRANSPORT_TIMEOUT, connection.socket.close())
                .await
            {
                warn!(
                    NetworkSchema::new(&network_context)
                        .remote_peer(&peer_id),
                    error = %e,
                    "{} Closing connection with Peer {} failed with error: {}",
                    network_context,
                    peer_id.short_str(),
                    e
                );
            };
        };
        self.executor.spawn(drop_fut);
    }

    fn add_peer(&mut self, connection: Connection<TSocket>) -> Result<(), Error> {
        let conn_meta = connection.metadata.clone();
        let peer_id = conn_meta.remote_peer_id;

        // Make a disconnect if you've connected to yourself
        if self.network_context.peer_id() == peer_id {
            debug_assert!(false, "Self dials shouldn't happen");
            warn!(
                NetworkSchema::new(&self.network_context)
                    .connection_metadata_with_address(&conn_meta),
                "Received self-dial, disconnecting it"
            );
            self.disconnect(connection);
            return Ok(());
        }

        let mut send_new_peer_notification = true;

        // Check for and handle simultaneous dialing
        let existing_origin = self
            .active_peers
            .get(&peer_id)
            .map(|(curr_conn_metadata, _)| curr_conn_metadata.origin);
        if let Some(existing_origin) = existing_origin {
            // Cool down inbound/inbound replacement: the first duplicate
            // inbound connection may replace the existing one (e.g. a
            // legitimate reconnect), but further duplicates within the
            // cooldown window are rejected and the live connection is kept.
            // Without this, a peer repeatedly dialing with the same PeerId
            // bypasses the inbound connection limit (which is skipped for
            // already-active peers) and forces a handshake/teardown storm.
            if existing_origin == ConnectionOrigin::Inbound
                && conn_meta.origin == ConnectionOrigin::Inbound
            {
                let now = self.time_service.now();
                if self.inbound_replacement_in_cooldown(peer_id, now) {
                    // Sampled: duplicates can arrive at flood rate.
                    sample!(
                        SampleRate::Duration(Duration::from_secs(15)),
                        info!(
                            NetworkSchema::new(&self.network_context).remote_peer(&peer_id),
                            "{} Rejecting duplicate inbound connection from Peer {}: inbound replacement cooldown in effect, keeping existing connection",
                            self.network_context,
                            peer_id.short_str()
                        )
                    );
                    counters::connections_rejected(
                        &self.network_context,
                        ConnectionOrigin::Inbound,
                    )
                    .inc();
                    self.disconnect(connection);
                    return Ok(());
                }
                self.last_inbound_replacement_times.insert(peer_id, now);
            }
            if Self::simultaneous_dial_tie_breaking(
                self.network_context.peer_id(),
                peer_id,
                existing_origin,
                conn_meta.origin,
            ) {
                let (_, peer_handle) = self
                    .active_peers
                    .remove(&peer_id)
                    .expect("active peer checked above");
                // Drop the existing connection and replace it with the new connection
                drop(peer_handle);
                info!(
                    NetworkSchema::new(&self.network_context).remote_peer(&peer_id),
                    "{} Closing existing connection with Peer {} to mitigate simultaneous dial",
                    self.network_context,
                    peer_id.short_str()
                );
                send_new_peer_notification = false;
            } else {
                info!(
                    NetworkSchema::new(&self.network_context).remote_peer(&peer_id),
                    "{} Closing incoming connection with Peer {} to mitigate simultaneous dial",
                    self.network_context,
                    peer_id.short_str()
                );
                // Drop the new connection and keep the one already stored in active_peers
                self.disconnect(connection);
                return Ok(());
            }
        }

        // TODO: Add label for peer.
        let (peer_reqs_tx, peer_reqs_rx) = aptos_channel::new(
            QueueStyle::FIFO,
            self.channel_size,
            Some(&counters::PENDING_NETWORK_REQUESTS),
        );

        // Create a per-peer inbound rate limiter (if configured)
        let inbound_rate_limiter = self.inbound_rate_limit_config.as_ref().and_then(|config| {
            InboundMessageRateLimiter::new(
                config.inbound_messages_per_second,
                config.inbound_bytes_per_second,
                self.time_service.clone(),
            )
        });

        // Initialize a new Peer actor for this connection.
        let peer = Peer::new(
            self.network_context,
            self.executor.clone(),
            self.time_service.clone(),
            connection,
            self.transport_notifs_tx.clone(),
            peer_reqs_rx,
            self.upstream_handlers.clone(),
            Duration::from_millis(constants::INBOUND_RPC_TIMEOUT_MS),
            constants::MAX_CONCURRENT_INBOUND_RPCS,
            constants::MAX_CONCURRENT_OUTBOUND_RPCS,
            self.max_frame_size,
            self.max_message_size,
            inbound_rate_limiter,
        );
        self.executor.spawn(peer.start());

        // Save connection metadata to peers_and_metadata and active_peers.
        // We insert into peers_and_metadata first (requires a clone), then
        // move conn_meta into active_peers to avoid an extra clone.
        self.peers_and_metadata.insert_connection_metadata(
            PeerNetworkId::new(self.network_context.network_id(), peer_id),
            conn_meta.clone(),
        )?;
        // Send NewPeer notification to connection event handlers before consuming conn_meta.
        if send_new_peer_notification {
            let notif = ConnectionNotification::NewPeer(
                conn_meta.clone(),
                self.network_context.network_id(),
            );
            self.send_conn_notification(peer_id, notif);
        }
        self.active_peers.insert(peer_id, (conn_meta, peer_reqs_tx));

        Ok(())
    }

    /// Sends a `ConnectionNotification` to all event handlers, warns on failures
    fn send_conn_notification(&mut self, peer_id: PeerId, notification: ConnectionNotification) {
        for handler in self.connection_event_handlers.iter_mut() {
            if let Err(e) = handler.push(peer_id, notification.clone()) {
                warn!(
                    NetworkSchema::new(&self.network_context)
                        .remote_peer(&peer_id),
                    error = ?e,
                    connection_notification = notification,
                    "{} Failed to send notification {} to handler for peer: {}. Error: {:?}",
                    self.network_context,
                    notification,
                    peer_id.short_str(),
                    e
                );
            }
        }
    }
}
