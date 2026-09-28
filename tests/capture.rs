//! The recording proxy, in front of a real HTTP environment.

mod common;

use std::sync::Arc;

use common::Environment;
use serde_json::json;
use telos_system_core::capture::{Capture, CaptureProxy};
use telos_system_core::composition::Deadline;
use telos_system_core::steps::ingest::EnvelopeIngest;
use telos_system_core::steps::{Ids, Ingest};
use telos_system_core::telemetry::StepContext;
use telos_system_core::values::{CAPTURE, ENVIRONMENT, Input};

#[test]
fn the_proxy_forwards_a_get_and_records_the_exchange() {
    let environment = Environment::start();
    let proxy = CaptureProxy::start(&environment.url, 10000).unwrap();
    proxy.label(Some("W-0001".into()));
    let page = ureq::get(&format!("{}/", proxy.url()))
        .call()
        .unwrap()
        .into_string()
        .unwrap();
    let exchanges = proxy.drain();
    proxy.close();
    assert!(page.contains("kestrel"));
    let seen: Vec<(&str, &str, u16, Option<&str>)> = exchanges
        .iter()
        .map(|e| {
            (
                e.method.as_str(),
                e.path.as_str(),
                e.status,
                e.work_order_id.as_deref(),
            )
        })
        .collect();
    assert_eq!(seen, [("GET", "/", 200, Some("W-0001"))]);
    assert!(exchanges[0].response_body.contains("kestrel"));
}

#[test]
fn the_proxy_records_the_body_of_a_post() {
    let environment = Environment::start();
    let proxy = CaptureProxy::start(&environment.url, 10000).unwrap();
    let reply = ureq::post(&format!("{}/answer", proxy.url()))
        .set("Content-Type", "application/json")
        .send_string(&json!({"word": "kestrel"}).to_string())
        .unwrap()
        .into_string()
        .unwrap();
    let exchange = proxy.drain().remove(0);
    proxy.close();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&reply).unwrap()["ok"],
        true
    );
    assert_eq!(
        *environment.posts.lock().unwrap(),
        [json!({"word": "kestrel"})]
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&exchange.request_body).unwrap(),
        json!({"word": "kestrel"})
    );
}

#[test]
fn a_captured_exchange_becomes_a_record_whose_source_is_the_environment() {
    let environment = Environment::start();
    let proxy = CaptureProxy::start(&environment.url, 10000).unwrap();
    proxy.label(Some("W-0001".into()));
    ureq::get(&format!("{}/", proxy.url())).call().unwrap();
    let exchange = proxy.drain().remove(0);
    proxy.close();
    let mut cx = StepContext::new("key", 1, None, Arc::new(Deadline::new(60.0)));
    let ingest = EnvelopeIngest {
        ids: Arc::new(Ids::default()),
        max_evidence_chars: 1000,
    };
    let records = ingest.run(&mut cx, &[Input::Exchange(exchange)]).unwrap();
    let sources: Vec<(Option<&str>, Option<&str>, Option<&str>)> = records
        .iter()
        .map(|r| {
            (
                r.principal.as_deref(),
                r.channel.as_deref(),
                r.work_order_id.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        sources,
        [(Some(ENVIRONMENT), Some(CAPTURE), Some("W-0001"))]
    );
    assert!(records[0].content.contains("kestrel"));
}
