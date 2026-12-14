// SPDX-License-Identifier: AGPL-3.0-only
// @id TEST-FUZZ-extract-016 @fr FR-38 @type PROPERTY
#![no_main]
use fouralldb_core::extract::{ExtractLimits, extractors};

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let lim = ExtractLimits { max_entries: 50, ..ExtractLimits::default() };
    for ex in extractors() {
        let _ = ex.extract(data, fouralldb_core::extract::Coverage::Whole, &lim);
    }
});
