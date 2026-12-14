// SPDX-License-Identifier: AGPL-3.0-only
// @id TEST-FUZZ-cypher-014 @fr NFR-03 @type PROPERTY
#![no_main]
use fouralldb_core::cypher::{Limits, Mode, Params, mem::MemGraph, parse};

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else { return };
    let mut g = MemGraph::default();
    let owner = fouralldb_core::id::new_id();
    let anchor = g.add_anchor(owner, "c");
    let lim = Limits { max_steps: 20_000, max_creates: 200, ..Limits::default() };
    if let Ok(st) = parse(s, Mode::Write) {
        let _ = st.run_write(&g, anchor, owner, &Params::new(), &lim);
    }
    if let Ok(st) = parse(s, Mode::Read) {
        let _ = st.run_read(&g, Some(anchor), &Params::new(), &lim);
    }
});
