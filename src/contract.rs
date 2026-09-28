//! The contract: its schemas, embedded at build time, its version, and validation.

use std::collections::HashMap;
use std::sync::OnceLock;

use jsonschema::{Retrieve, Uri, Validator};
use serde_json::Value;

include!(concat!(env!("OUT_DIR"), "/schemas.rs"));

/// The schemas by name, parsed once.
fn parsed() -> &'static HashMap<&'static str, Value> {
    static PARSED: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    PARSED.get_or_init(|| {
        SCHEMAS
            .iter()
            .map(|(name, text)| {
                (
                    *name,
                    serde_json::from_str(text).expect("a contract schema"),
                )
            })
            .collect()
    })
}

/// The version of the contract: the constant every schema fixes for `contract_version`.
pub fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        parsed()["record"]["properties"]["contract_version"]["const"]
            .as_str()
            .expect("the record schema fixes the contract version")
            .to_string()
    })
}

struct ByUrn;

impl Retrieve for ByUrn {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let name = uri.as_str().trim_start_matches("urn:telos-contracts:");
        parsed()
            .get(name)
            .cloned()
            .ok_or_else(|| format!("no contract schema {uri}").into())
    }
}

fn validators() -> &'static HashMap<&'static str, Validator> {
    static VALIDATORS: OnceLock<HashMap<&'static str, Validator>> = OnceLock::new();
    VALIDATORS.get_or_init(|| {
        parsed()
            .iter()
            .map(|(name, schema)| {
                let validator = jsonschema::options()
                    .with_retriever(ByUrn)
                    .build(schema)
                    .unwrap_or_else(|e| panic!("the schema {name} does not build: {e}"));
                (*name, validator)
            })
            .collect()
    })
}

/// Validate a document against the contract schema of this name.
pub fn validate(name: &str, document: &Value) -> Result<(), String> {
    let validator = validators()
        .get(name)
        .ok_or_else(|| format!("no contract schema {name}"))?;
    validator
        .validate(document)
        .map_err(|e| format!("{name}: {e} at {}", e.instance_path()))
}
