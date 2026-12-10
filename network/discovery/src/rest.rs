// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{validator_set::extract_validator_set_updates_with_pq, DiscoveryError};
use aptos_config::{
    config::{BaseConfig, NodeType, PeerSet},
    network_id::NetworkContext,
};
use aptos_logger::info;
use aptos_rest_client::{aptos_api_types::AptosErrorCode, error::RestError};
use aptos_time_service::{Interval, TimeService, TimeServiceTrait};
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::{ValidatorPqNetworkSet, ValidatorSet},
};
use futures::{executor::block_on, Stream};
use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

const VALIDATOR_SET_RESOURCE: &str = "0x1::stake::ValidatorSet";
const VALIDATOR_PQ_NETWORK_SET_RESOURCE: &str = "0x1::pq_network_config::ValidatorPqNetworkSet";

/// Classify the REST response for the optional `ValidatorPqNetworkSet` resource:
/// - `Ok(resp)` -> `Ok(Some(pq_set))`
/// - `404` + `AptosErrorCode::ResourceNotFound` (resource not yet initialized on a legacy chain)
///   -> `Ok(None)`
/// - Any other error (including `404 VersionNotFound` from a lagging replica, 5xx, timeout, or
///   decode failure) -> `Err(DiscoveryError::Rest(err))` so transient/adversarial REST failures
///   never silently clear discovered PQ keys.
fn handle_optional_pq_set_response(
    response: Result<ValidatorPqNetworkSet, RestError>,
) -> Result<Option<ValidatorPqNetworkSet>, DiscoveryError> {
    match response {
        Ok(pq_set) => Ok(Some(pq_set)),
        Err(RestError::Api(api_err))
            if api_err.status_code.as_u16() == 404
                && api_err.error.error_code == AptosErrorCode::ResourceNotFound =>
        {
            Ok(None)
        },
        Err(err) => Err(DiscoveryError::Rest(err)),
    }
}

/// A discovery stream that uses the REST client to determine the validator
/// set nodes.  Useful for when genesis is significantly far behind in time
pub struct RestStream {
    network_context: NetworkContext,
    rest_client: aptos_rest_client::Client,
    interval: Pin<Box<Interval>>,
    node_type: NodeType,
    base_config: BaseConfig,
}

impl RestStream {
    pub(crate) fn new(
        network_context: NetworkContext,
        rest_url: url::Url,
        interval_duration: Duration,
        time_service: TimeService,
        node_type: NodeType,
        base_config: BaseConfig,
    ) -> Self {
        RestStream {
            network_context,
            rest_client: aptos_rest_client::Client::new(rest_url),
            interval: Box::pin(time_service.interval(interval_duration)),
            node_type,
            base_config,
        }
    }

    async fn fetch_peer_set(&self) -> Result<PeerSet, DiscoveryError> {
        let validator_set_resp = self
            .rest_client
            .get_account_resource_bcs::<ValidatorSet>(AccountAddress::ONE, VALIDATOR_SET_RESOURCE)
            .await
            .map_err(DiscoveryError::Rest)?;
        let ledger_version = validator_set_resp.state().version;
        let validator_set = validator_set_resp.into_inner();

        // Query ValidatorPqNetworkSet at the exact same ledger version so the validator set
        // and PQ key set stay consistent across epoch boundaries.
        let pq_resp = self
            .rest_client
            .get_account_resource_at_version_bcs::<ValidatorPqNetworkSet>(
                AccountAddress::ONE,
                VALIDATOR_PQ_NETWORK_SET_RESOURCE,
                ledger_version,
            )
            .await
            .map(|r| r.into_inner());
        let pq_set = handle_optional_pq_set_response(pq_resp)?;

        Ok(extract_validator_set_updates_with_pq(
            self.network_context,
            validator_set,
            pq_set,
            self.node_type,
            &self.base_config,
        ))
    }
}

impl Stream for RestStream {
    type Item = Result<PeerSet, DiscoveryError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Wait for delay, or add the delay for next call
        futures::ready!(self.interval.as_mut().poll_next(cx));

        // Retrieve the onchain resources at the interval
        // TODO there should be a better way than converting this to a blocking call
        let response = block_on(self.fetch_peer_set());
        if let Err(ref err) = response {
            info!(
                "Failed to retrieve validator set by REST discovery {:?}",
                err
            );
        }
        Poll::Ready(Some(response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_rest_client::{
        aptos_api_types::{AptosError, AptosErrorCode},
        error::AptosErrorResponse,
    };

    fn make_api_error(status: u16, code: AptosErrorCode) -> RestError {
        let status_code = match status {
            404 => reqwest::StatusCode::NOT_FOUND,
            500 => reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            _ => panic!("unexpected test status code {}", status),
        };
        RestError::Api(AptosErrorResponse {
            error: AptosError::new_with_error_code("err".to_string(), code),
            state: None,
            status_code,
        })
    }

    #[test]
    fn test_handle_optional_pq_set_response() {
        let pq_set = ValidatorPqNetworkSet::default();
        assert_eq!(
            handle_optional_pq_set_response(Ok(pq_set.clone())).unwrap(),
            Some(pq_set)
        );

        // 404 ResourceNotFound -> graceful None for pre-PQ chains.
        let not_found = make_api_error(404, AptosErrorCode::ResourceNotFound);
        assert_eq!(
            handle_optional_pq_set_response(Err(not_found)).unwrap(),
            None
        );

        // 404 VersionNotFound (e.g. lagging REST replica) -> propagated as Err (must NOT clear PQ keys).
        let version_not_found = make_api_error(404, AptosErrorCode::VersionNotFound);
        assert!(matches!(
            handle_optional_pq_set_response(Err(version_not_found)),
            Err(DiscoveryError::Rest(_))
        ));

        // 500 InternalError -> propagated as Err (must NOT silently downgrade PQ keys).
        let server_err = make_api_error(500, AptosErrorCode::InternalError);
        assert!(matches!(
            handle_optional_pq_set_response(Err(server_err)),
            Err(DiscoveryError::Rest(_))
        ));
    }
}
