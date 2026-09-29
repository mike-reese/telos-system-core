//! The telemetry vocabulary: `telemetry.schema.json` at the root of the repository is the
//! vocabulary of the code, every event's schema and every measurement. A change to either shows
//! as a change to that file.

use telos_system_core::events::{CORE, vocabulary};
use telos_system_core::registry;

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/telemetry.schema.json");

#[test]
fn the_committed_vocabulary_is_the_vocabulary_of_the_code() {
    let code = serde_json::to_string_pretty(&vocabulary()).unwrap() + "\n";
    if std::env::var_os("TELEMETRY_SCHEMA_WRITE").is_some() {
        std::fs::write(FILE, &code).unwrap();
    }
    let committed = std::fs::read_to_string(FILE).unwrap_or_default();
    assert!(
        committed == code,
        "telemetry.schema.json is not the vocabulary of the code. Review the change, then write \
         the file with: TELEMETRY_SCHEMA_WRITE=1 cargo test --test vocabulary"
    );
}

#[test]
fn the_catalog_declares_the_measurements_of_the_vocabulary() {
    assert_eq!(
        registry::catalog()["measurements"],
        vocabulary()["measurements"]
    );
}

#[test]
fn the_four_core_measurements_are_declared_as_costs() {
    let declared = vocabulary()["measurements"].clone();
    for core in CORE {
        let found = declared
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == core.name().as_str())
            .unwrap_or_else(|| panic!("{} is not declared", core.name()));
        assert_eq!(found["role"], "cost");
    }
}
