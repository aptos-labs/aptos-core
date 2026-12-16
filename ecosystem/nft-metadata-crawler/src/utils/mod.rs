// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

pub mod constants;
pub mod counters;
pub mod database;
pub mod gcs;
pub mod image_optimizer;
pub mod json_parser;
pub mod uri_parser;

use aptos_retrier::ExponentWithLimitDelay;
use constants::MAX_RETRY_TIME_SECONDS;

/// Exponential backoff bounded by `MAX_RETRY_TIME_SECONDS` of wall-clock time.
pub(crate) fn retry_strategy() -> ExponentWithLimitDelay {
    ExponentWithLimitDelay::new(500, 60_000, MAX_RETRY_TIME_SECONDS * 1000)
}
