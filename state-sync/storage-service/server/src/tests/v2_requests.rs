// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::tests::{mock::MockClient, utils};
use aptos_config::config::StorageServiceConfig;
use aptos_storage_service_types::{requests::DataRequest, StorageServiceError};
use claims::assert_matches;

#[tokio::test]
async fn test_v2_request_returns_error_when_v2_is_disabled() {
    // Create a storage config with transaction data v2 disabled
    let storage_config = StorageServiceConfig {
        enable_transaction_data_v2: false,
        ..Default::default()
    };

    // Create the storage client and server
    let (mut mock_client, service, _, _, _) = MockClient::new(None, Some(storage_config));
    tokio::spawn(service.start());

    // Send a transaction data v2 request
    let data_request = DataRequest::get_transaction_data_with_proof(
        1,     // proof_version
        0,     // start_version
        1,     // end_version
        false, // include_events
        1024,  // max_response_bytes
    );
    let response = utils::send_storage_request(&mut mock_client, false, data_request).await;

    // Verify that the server returns an explicit invalid request error
    assert_matches!(
        response,
        Err(StorageServiceError::InvalidRequest(message))
            if message.contains("which is not supported")
    );
}
