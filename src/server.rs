//! The front: one call, the submission of a prompt.
//!
//! The system is built once at start. Each accepted prompt gets the system's own id, the
//! `submission_id` of its receipt, is queued, and runs after the one before it, in one worker
//! thread. The front refuses no later prompt. The end of a prompt's work is its `terminal`
//! record; the front serves no other call.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};

use crate::composition::System;
use crate::contract;
use crate::outer::run_prompt;

pub const SUBMISSIONS: &str = "/interface/submissions";

fn reply(request: tiny_http::Request, status: u16, body: &Value) {
    let header = Header::from_bytes("Content-Type", "application/json").unwrap();
    let _ = request.respond(
        Response::from_string(body.to_string())
            .with_status_code(status)
            .with_header(header),
    );
}

fn receipt(body: &Value) -> Result<Value, String> {
    contract::validate("submission", body)?;
    let id: String = format!(
        "submission-{}",
        &crate::values::sha256(&format!("{}{body}", crate::values::now()))[..12]
    );
    let receipt = json!({"contract_version": contract::version(), "submission_id": id});
    contract::validate("submission_receipt", &receipt)?;
    Ok(receipt)
}

/// Serve the front until `stop` is set. `on_bound` runs once the listener is bound.
pub fn serve(
    system: Arc<System>,
    address: &str,
    stop: Arc<AtomicBool>,
    on_bound: impl FnOnce(),
) -> std::io::Result<()> {
    let server = Server::http(address).map_err(std::io::Error::other)?;
    on_bound();
    let (queue, prompts) = mpsc::channel::<(String, String)>();
    let worker = system.clone();
    thread::spawn(move || {
        for (task, prompt_id) in prompts {
            let ran = catch_unwind(AssertUnwindSafe(|| run_prompt(&worker, &task, &prompt_id)));
            if ran.is_err() {
                worker.recorder.terminal(
                    "failed",
                    "error",
                    "the loop ended by a fault in the process",
                    worker.deadline.elapsed(),
                );
            }
        }
    });
    while !stop.load(Ordering::SeqCst) {
        let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        if request.method() != &Method::Post || request.url() != SUBMISSIONS {
            reply(request, 404, &json!({"error": "not found"}));
            continue;
        }
        let mut text = String::new();
        let _ = request.as_reader().read_to_string(&mut text);
        let parsed: Result<Value, String> = serde_json::from_str(&text).map_err(|e| e.to_string());
        match parsed.and_then(|body| receipt(&body).map(|r| (body, r))) {
            Ok((body, receipt)) => {
                reply(request, 201, &receipt);
                let task = body["task"].as_str().unwrap_or_default().to_string();
                let prompt_id = receipt["submission_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let _ = queue.send((task, prompt_id));
            }
            Err(error) => reply(request, 400, &json!({"error": error})),
        }
    }
    Ok(())
}
