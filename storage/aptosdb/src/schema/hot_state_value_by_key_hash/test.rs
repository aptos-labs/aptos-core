// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::*;
use aptos_crypto::HashValue;
use aptos_schemadb::{schema::fuzzing::assert_encode_decode, test_no_panic_decoding};
use proptest::prelude::*;

proptest! {
    #[test]
    fn test_encode_decode(
        state_key in any::<HashValue>(),
        version in any::<Version>(),
        entry in any::<Option<HotStateEntry>>(),
    ) {
        assert_encode_decode::<HotStateValueByKeyHashSchema>(&(state_key, version), &entry);
    }

    #[test]
    fn test_decode_legacy(entry in any::<Option<LegacyHotStateEntry>>()) {
        let data = bcs::to_bytes(&entry).expect("legacy entry must serialize");
        let decoded =
            <Option<HotStateEntry> as ValueCodec<HotStateValueByKeyHashSchema>>::decode_value(
                &data,
            )
            .expect("legacy entry must decode");
        prop_assert_eq!(decoded, entry.map(Into::into));
    }
}

test_no_panic_decoding!(HotStateValueByKeyHashSchema);
