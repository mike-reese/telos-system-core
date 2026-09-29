//! Embeds the contract's JSON schemas from the directory `CONTRACT_SCHEMAS`.

// A build script's stdout is Cargo's directives, not the records of the process.
#![allow(clippy::disallowed_macros)]

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=CONTRACT_SCHEMAS");
    let dir = PathBuf::from(
        env::var("CONTRACT_SCHEMAS").expect("CONTRACT_SCHEMAS must name the contract's schemas"),
    );
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".schema.json"))
        .collect();
    names.sort();
    let mut code = String::from("pub const SCHEMAS: &[(&str, &str)] = &[\n");
    for name in &names {
        let path = dir.join(name);
        let short = name.trim_end_matches(".schema.json");
        writeln!(
            code,
            "    ({short:?}, include_str!({:?})),",
            path.display().to_string()
        )
        .unwrap();
    }
    code.push_str("];\n");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("schemas.rs");
    fs::write(out, code).unwrap();
}
