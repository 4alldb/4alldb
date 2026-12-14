// SPDX-License-Identifier: AGPL-3.0-only
//! Static checks of the files used to install and run the service.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    reason = "test code: a failed unwrap/expect is the test failure"
)]

fn read(rel: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(rel),
    )
    .unwrap()
}

// @id TEST-INT-svc-unit-100 @fr OR-02 @type INTEGRATION
#[test]
fn the_systemd_unit_runs_the_installed_server_as_a_service_user_and_stops_with_sigterm() {
    let unit = read("deploy/4alldbd.service");
    // Por quê: the requester moved the configuration to /etc/4alldb.conf (ADR-0021, 2026-12-11).
    for line in [
        "ExecStart=/usr/local/bin/4alldbd --config /etc/4alldb.conf",
        "User=4alldb",
        "KillSignal=SIGTERM",
        "Restart=on-failure",
        "WantedBy=multi-user.target",
        "ReadWritePaths=/var/lib/4alldb",
    ] {
        assert!(unit.lines().any(|l| l.trim() == line), "unit lacks {line}");
    }
    let cfg = read("deploy/4alldb.conf");
    let parsed = fouralldb_server::config::Config::load(Some(&cfg), &[], &[]).unwrap();
    parsed.validate().unwrap();
    assert_eq!((parsed.bind.as_str(), parsed.port), ("127.0.0.1", 16180));
    // Binaries stay inside the database; external stores belong to the enterprise edition.
    assert_eq!(
        parsed.binaries.get("store").map(String::as_str),
        Some("internal")
    );
    let install = read("scripts/install.sh");
    assert!(
        install.contains("/etc/4alldb.conf"),
        "installer writes /etc/4alldb.conf"
    );
    assert!(
        install
            .contains("install -m 0644 deploy/4alldbd.service /etc/systemd/system/4alldbd.service")
    );
    assert!(
        !install.contains("FOURALLDB_ADMIN_PASSWORD=admin"),
        "no fixed default password"
    );
}
