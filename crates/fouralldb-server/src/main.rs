// SPDX-License-Identifier: AGPL-3.0-only
//! `4alldbd`, community edition.

fn main() -> std::process::ExitCode {
    fouralldb_server::app::run(&fouralldb_server::edition::Community)
}
