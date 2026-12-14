// SPDX-License-Identifier: AGPL-3.0-only
// @id TEST-FUZZ-frame-015 @fr NFR-03 @type PROPERTY
#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let mut rest = data;
    while let Ok(Some((_, used))) = fouralldb_proto::Frame::decode(rest) {
        rest = &rest[used..];
    }
});
