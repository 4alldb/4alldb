#!/usr/bin/env bash
# Sentinel gate (AGENTS.md §5.1/§5.8): inject a temporary bug, require a failing test, restore.
set -uo pipefail
cd "$(dirname "$0")/.."
fails=0
run() { # file, sed expression, cargo test args...
  local file=$1 expr=$2; shift 2
  cp "$file" "$file.sentinel"
  sed -i "$expr" "$file"
  if cmp -s "$file" "$file.sentinel"; then echo "SENTINEL-NOOP $file: $expr"; fails=$((fails+1)); mv "$file.sentinel" "$file"; return; fi
  if ! cargo test -q --no-run "$@" >/dev/null 2>&1; then echo "SENTINEL-BROKEN (does not compile) $file: $expr"; fails=$((fails+1))
  # A mutant may hang instead of failing: the time limit counts as caught.
  elif timeout 180 cargo test -q "$@" >/dev/null 2>&1; then echo "SENTINEL-MISSED $file: $expr"; fails=$((fails+1))
  else echo "sentinel caught: $file: $expr"; fi
  # A restored file is older than the mutant's build: touch it, or cargo keeps the mutant.
  mv "$file.sentinel" "$file"; touch "$file"
}
C=crates/fouralldb-core
run $C/src/engine/records.rs 's/CmpOp::Eq => \*val == enc.as_slice(),/CmpOp::Eq => *val >= enc.as_slice(),/' -p fouralldb-core --test engine_admin an_index_gives
run $C/src/engine/graph.rs 's/            delete_node(tx, nid)?;/            let _ = nid;/' -p fouralldb-core --test engine_records delete_removes_owned
run $C/src/blob/mod.rs 's/if raw.len() != loc.raw as usize || blake3::hash(&raw).as_bytes() != hash {/if raw.len() != loc.raw as usize {/' -p fouralldb-core --lib flipped_byte
run $C/src/engine/records.rs 's/        let graph = prepare_graph(ctx, &r.graph)?;/        let graph = prepare_graph(ctx, \&r.graph).unwrap_or_else(|_| prepare_graph(ctx, \&Text { arg: Arg::Lit(json!("SET self:X")), offset: 0 }).expect("sentinel"));/' -p fouralldb-core --test engine_records insert_with_invalid_cypher
run $C/src/i18n.rs 's/Lang::PtBr => (\&PT, include_str!("..\/i18n\/pt-BR.toml")),/Lang::PtBr => (\&PT, "\\"x\\" = \\"y\\""),/' -p fouralldb-core --lib catalogs_have_the_same_keys
run $C/src/engine/records.rs 's/        add_chunk_refs(tx, \&list, -1)?;/        let _ = \&list;/' -p fouralldb-core --test engine_binary replacing_or_removing
run $C/src/engine/records.rs 's/    for p in \&pb.passages {/    for p in pb.passages.iter().take(1) {/' -p fouralldb-core --test engine_binary a_binary_adds_metadata
run $C/src/extract/formats.rs 's/        m.insert("width".into(), Value::from(size.width as u64));//' -p fouralldb-core --lib images_report
# -- Unique space (FR-67/68/70; plan 17 phase 1) --
run $C/src/engine/records.rs 's/if total2 as u64 != n {/if false {/g' -p fouralldb-core --test engine_records multi_delete_with_expect_mismatch
run $C/src/engine/records.rs 's/^        if ctx.cancelled() {/        if false \&\& ctx.cancelled() {/;s/^            if ctx.cancelled() {/            if false \&\& ctx.cancelled() {/' -p fouralldb-core --test engine_records cancelled_mass_write_commits_nothing
run $C/src/engine/mod.rs 's/if scope.is_multi() => Role::Admin,/if false => Role::Admin,/' -p fouralldb-core --test engine_records mass_write_requires_admin_role
# -- Graph first class (FR-71/72; plan 17 phase 2 U3) --
run $C/src/engine/graph.rs 's/        if n.owner.is_some() || n.labels/        if n.owner.is_some_and(|o| o != Uuid::nil()) || n.labels/' -p fouralldb-core --test engine_records free_element_survives_gc_and_record_deletion
run $C/src/engine/graph.rs 's/    for (id, n) in \&d.updated_nodes {/    for (id, n) in d.updated_nodes.iter().filter(|_| false) {/' -p fouralldb-core --test engine_records graph_write_set_on_owned_needs_force
# -- Post-evaluation fronts: group commit, model v2, EXPORT/IMPORT, REQUIRE, SHOW SLOW, hints --
run $C/src/engine/mod.rs 's/^    ctx.engine.barrier()?;/    let _ = ctx;/' -p fouralldb-core --test engine_records concurrent_inserts
run $C/src/embed.rs 's/Kind::Multilingual => multi_table(),/Kind::Multilingual => table(),/' -p fouralldb-core --test embed_eval default_model_retrieves
run $C/src/engine/transfer/export.rs 's/if subset.leaves_out(&from) || subset.leaves_out(&to) {/if false {/' -p fouralldb-core --test engine_transfer export_where
run $C/src/engine/transfer/import.rs 's/.filter(|r| r\["ref"\].as_str().is_some_and(|x| !known.contains_key(x)))/.filter(|_| true)/' -p fouralldb-core --test engine_transfer importing_the_same_bundle
run $C/src/engine/records.rs 's/if p.require.is_on() \&\& delta.unmatched_matches > 0 {/if false {/' -p fouralldb-core --test engine_records require_match_fails
run $C/src/engine/records.rs 's/rows >= HINT_MIN_SCAN/rows >= 1/' -p fouralldb-core --test engine_records a_big_unindexed_filter
run $C/src/engine/mod.rs 's/if q.len() == SLOW_LOG_CAP {/if q.len() == 100_000 {/' -p fouralldb-core --test engine_admin show_slow
run $C/src/engine/admin.rs 's/            if found.get(k) != Some(v) {/            if false {/' -p fouralldb-core --test engine_admin restore_verifies
run $C/src/engine/admin.rs 's/    db.compact(redb::CompactionMode::Balanced)/    Ok::<bool, redb::CompactionError>(false)/' -p fouralldb-core --test engine_admin offline_compaction
# -- Edition split: subsets, HELP and streamed checksums --
run $C/src/engine/transfer/export.rs 's/(None, Some(_)) => Some(all_ids(&kv, &colls)?),/(None, Some(_)) => None,/' -p fouralldb-core --test engine_transfer export_of_some_collections
run $C/src/engine/admin.rs 's/    let extra = ctx.engine.cfg.help;/    let extra: \&[HelpTopic] = \&[("GRANT", "GRANT", "GRANT")];/' -p fouralldb-core --test engine_edition help_lists_only
run $C/src/engine/transfer/import.rs 's/std::io::copy(&mut file, &mut hasher).map_err(io_err)?;/file.read_to_end(\&mut bytes).map_err(io_err)?; hasher.update(\&bytes);/' -p fouralldb-cli --test e2e importing_a_bundle
# -- HTTP API (ADR-0029) --
H=crates/fouralldb-server/src/http.rs
run $H 's/let (user, role) = authenticate(&state, req.headers().get(header::AUTHORIZATION)).await?;/let (user, role) = authenticate(\&state, req.headers().get(header::AUTHORIZATION)).await.unwrap_or(("admin".into(), Role::Admin));/' -p fouralldb-server --test http every_route_needs
run $H 's/if all.get(&id)?.user != user {/if all.get(\&id)?.user.is_empty() \&\& user.is_empty() {/' -p fouralldb-server --lib an_upload_belongs
run $H 's/if raw.len() + data.len() > MAX_REQUEST_BYTES {/if false {/;s/if body.size_hint().lower() > limit {/if false {/' -p fouralldb-server --test http oversized_mistyped
run $H 's/if size > limit {/if false {/' -p fouralldb-server --test http uploads_refuse_paths
run $H 's/flag.store(true, Ordering::Relaxed);/let _ = flag;/' -p fouralldb-server --test http closing_the_connection
run $H 's/.header_read_timeout(HEADER_TIMEOUT)/.header_read_timeout(None)/' -p fouralldb-server --test http idle_http_connections
run $H 's/let n = b.len().min(256 << 10);/let n = b.len();/;s/mpsc::channel(8)/mpsc::channel(4096)/' -p fouralldb-server --test http a_large_binary
echo "sentinel: $fails missed"
[ "$fails" -eq 0 ]
