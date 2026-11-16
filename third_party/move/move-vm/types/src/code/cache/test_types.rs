// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::code::{ModuleCode, WithSize, WithSizeEstimate};
use std::{ops::Deref, sync::Arc};

#[derive(Clone, Debug)]
pub struct MockDeserializedCode(usize);

impl MockDeserializedCode {
    pub fn new(value: usize) -> Self {
        Self(value)
    }

    pub fn value(&self) -> usize {
        self.0
    }
}

#[derive(Debug)]
pub struct MockVerifiedCode {
    code: Arc<MockDeserializedCode>,
    size_estimate_in_bytes: usize,
}

impl MockVerifiedCode {
    pub fn new(value: usize) -> Self {
        Self::with_size_estimate(value, 0)
    }

    pub fn with_size_estimate(value: usize, size_estimate_in_bytes: usize) -> Self {
        Self {
            code: Arc::new(MockDeserializedCode(value)),
            size_estimate_in_bytes,
        }
    }
}

impl WithSizeEstimate for MockVerifiedCode {
    fn size_estimate_in_bytes(&self) -> usize {
        self.size_estimate_in_bytes
    }
}

impl Deref for MockVerifiedCode {
    type Target = Arc<MockDeserializedCode>;

    fn deref(&self) -> &Self::Target {
        &self.code
    }
}

pub fn mock_deserialized_code<E>(
    value: usize,
    extension: E,
) -> Arc<ModuleCode<MockDeserializedCode, MockVerifiedCode, E>> {
    Arc::new(ModuleCode::from_deserialized(
        MockDeserializedCode::new(value),
        Arc::new(extension),
    ))
}

pub fn mock_verified_code<E>(
    value: usize,
    extension: E,
) -> Arc<ModuleCode<MockDeserializedCode, MockVerifiedCode, E>> {
    Arc::new(ModuleCode::from_verified(
        MockVerifiedCode::new(value),
        Arc::new(extension),
    ))
}

#[derive(Clone, Debug)]
pub struct MockExtension {
    mock_size: usize,
}

impl MockExtension {
    pub fn new(mock_size: usize) -> Self {
        Self { mock_size }
    }
}

impl WithSize for MockExtension {
    fn size_in_bytes(&self) -> usize {
        self.mock_size
    }
}

pub fn mock_extension(mock_size: usize) -> Arc<MockExtension> {
    Arc::new(MockExtension::new(mock_size))
}
