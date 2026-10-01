//! The view command: one HTML document for each view the catalog declares.

mod common;

use std::process::{Output, Stdio};

use common::BINARY;
use telos_system_core::process::command;

fn view(name: &str) -> Output {
    command(BINARY)
        .args(["view", name])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn the_loop_the_knowledge_the_browser_and_the_passes_views_each_print_one_document() {
    for name in ["loop", "knowledge", "browser", "passes"] {
        let output = view(name);
        assert!(output.status.success(), "view {name}");
        let document = String::from_utf8(output.stdout).unwrap();
        assert!(document.starts_with("<!doctype html>"), "view {name}");
        assert!(document.trim_end().ends_with("</html>"), "view {name}");
    }
}

#[test]
fn a_view_the_catalog_does_not_declare_exits_non_zero_and_prints_nothing() {
    let output = view("ledger");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}
