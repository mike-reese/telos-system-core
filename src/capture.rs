//! The capture step: how the agent reaches the environment.
//!
//! `null_form` gives the agent the environment's own address and captures nothing. `proxy` puts
//! a recording proxy in front of the environment and gives the agent the proxy's address. Each
//! request and its reply becomes one exchange, labeled with the work order in progress. The
//! proxy's records come from the transport, so their source is the environment, not the agent.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use tiny_http::{Header, Response, Server};

use crate::errors::Result;
use crate::events::ExchangeRecord;
use crate::telemetry::StepContext;
use crate::values::{now, sha256};

/// Headers that belong to one connection, or that would change the body, and are not forwarded.
const NOT_FORWARDED: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "host",
    "accept-encoding",
];
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(120);
const TEXT_TYPES: &[&str] = &[
    "text/",
    "json",
    "javascript",
    "xml",
    "x-www-form-urlencoded",
    "event-stream",
];

/// One request through the proxy and the reply the environment gave.
#[derive(Debug, Clone, Serialize)]
pub struct Exchange {
    pub n: usize,
    pub work_order_id: Option<String>,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub content_type: String,
    pub request_body: String,
    pub response_headers: Vec<(String, String)>,
    pub response_body: String,
    pub response_chars: usize,
    pub response_sha256: String,
    pub duration_ms: f64,
    pub time: String,
}

impl Exchange {
    /// The exchange as the `exchange` event holds it: the request and the size of the reply.
    pub fn record(&self, prompt_id: &str) -> ExchangeRecord {
        ExchangeRecord {
            prompt_id: prompt_id.to_string(),
            n: self.n,
            work_order_id: self.work_order_id.clone(),
            method: self.method.clone(),
            path: self.path.clone(),
            status: self.status,
            content_type: self.content_type.clone(),
            response_chars: self.response_chars,
            duration_ms: self.duration_ms,
        }
    }
}

/// The two forms of the capture step.
pub trait Capture: Send + Sync {
    /// The address the agent is given.
    fn url(&self) -> String;
    /// Each later exchange belongs to this work order.
    fn label(&self, work_order_id: Option<String>);
    /// The step: the exchanges since the last pass, in order.
    fn run(&self, context: &mut StepContext) -> Result<Vec<Exchange>>;
    fn close(&self);
}

/// `null_form`: the agent reaches the environment directly. Nothing is captured.
pub struct NoCapture {
    pub environment_url: String,
}

impl Capture for NoCapture {
    fn url(&self) -> String {
        self.environment_url.clone()
    }

    fn label(&self, _: Option<String>) {}

    fn run(&self, context: &mut StepContext) -> Result<Vec<Exchange>> {
        context.read = json!({"url": self.environment_url});
        context.produced = json!({"exchanges": 0});
        Ok(vec![])
    }

    fn close(&self) {}
}

struct Shared {
    upstream: String,
    max_body_chars: usize,
    pending: Mutex<Vec<Exchange>>,
    count: Mutex<usize>,
    work_order_id: Mutex<Option<String>>,
    agent: ureq::Agent,
}

/// `proxy`: a recording reverse proxy on 127.0.0.1, in front of the environment.
pub struct CaptureProxy {
    url: String,
    shared: Arc<Shared>,
    server: Arc<Server>,
}

impl CaptureProxy {
    pub fn start(environment_url: &str, max_body_chars: usize) -> std::io::Result<Self> {
        let server = Arc::new(Server::http("127.0.0.1:0").map_err(std::io::Error::other)?);
        let port = server
            .server_addr()
            .to_ip()
            .map(|a| a.port())
            .unwrap_or_default();
        let shared = Arc::new(Shared {
            upstream: environment_url.trim_end_matches('/').to_string(),
            max_body_chars,
            pending: Mutex::new(vec![]),
            count: Mutex::new(0),
            work_order_id: Mutex::new(None),
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(UPSTREAM_TIMEOUT)
                .build(),
        });
        let url = format!("http://127.0.0.1:{port}");
        let (accepting, local) = (server.clone(), url.clone());
        let for_requests = shared.clone();
        thread::spawn(move || {
            for request in accepting.incoming_requests() {
                let shared = for_requests.clone();
                let local = local.clone();
                thread::spawn(move || forward(&shared, &local, request));
            }
        });
        Ok(CaptureProxy {
            url,
            shared,
            server,
        })
    }

    pub fn drain(&self) -> Vec<Exchange> {
        std::mem::take(&mut *self.shared.pending.lock().unwrap())
    }
}

impl Capture for CaptureProxy {
    fn url(&self) -> String {
        self.url.clone()
    }

    fn label(&self, work_order_id: Option<String>) {
        *self.shared.work_order_id.lock().unwrap() = work_order_id;
    }

    fn run(&self, context: &mut StepContext) -> Result<Vec<Exchange>> {
        let exchanges = self.drain();
        context.read = json!({"url": self.url, "upstream": self.shared.upstream});
        context.produced = json!({
            "exchanges": exchanges.len(),
            "requests": exchanges.iter().take(50)
                .map(|e| format!("{} {} → {}", e.method, e.path, e.status)).collect::<Vec<_>>(),
        });
        Ok(exchanges)
    }

    fn close(&self) {
        self.server.unblock();
    }
}

fn text(data: &[u8], content_type: &str) -> String {
    if data.is_empty() {
        return String::new();
    }
    if content_type.is_empty() || TEXT_TYPES.iter().any(|t| content_type.contains(t)) {
        String::from_utf8_lossy(data).into_owned()
    } else {
        format!("<{} bytes of {content_type}>", data.len())
    }
}

fn cut(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn forward(shared: &Shared, local: &str, mut request: tiny_http::Request) {
    let started = Instant::now();
    let method = request.method().to_string();
    let path = request.url().to_string();
    let mut body = Vec::new();
    let _ = request.as_reader().read_to_end(&mut body);
    let request_type = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("content-type"))
        .map(|h| h.value.to_string())
        .unwrap_or_default();
    let mut outgoing = shared
        .agent
        .request(&method, &format!("{}{path}", shared.upstream));
    for header in request.headers() {
        let name = header.field.as_str().as_str().to_ascii_lowercase();
        if !NOT_FORWARDED.contains(&name.as_str()) {
            outgoing = outgoing.set(header.field.as_str().as_str(), header.value.as_str());
        }
    }
    let result = if body.is_empty() {
        outgoing.call()
    } else {
        outgoing.send_bytes(&body)
    };
    let reply = match result {
        Ok(reply) | Err(ureq::Error::Status(_, reply)) => Some(reply),
        Err(_) => None,
    };
    let (status, headers, data) = match reply {
        Some(reply) => {
            let status = reply.status();
            let headers: Vec<(String, String)> = reply
                .headers_names()
                .into_iter()
                .filter(|name| !NOT_FORWARDED.contains(&name.to_ascii_lowercase().as_str()))
                .filter_map(|name| {
                    let value = reply.header(&name)?.to_string();
                    let value = if name.eq_ignore_ascii_case("location")
                        && value.starts_with(&shared.upstream)
                    {
                        format!("{local}{}", &value[shared.upstream.len()..])
                    } else {
                        value
                    };
                    Some((name, value))
                })
                .collect();
            let mut data = Vec::new();
            let _ = reply.into_reader().read_to_end(&mut data);
            (status, headers, data)
        }
        None => (
            502,
            vec![("Content-Type".to_string(), "text/plain".to_string())],
            b"the environment did not answer".to_vec(),
        ),
    };
    let content_type = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let reply_text = text(&data, &content_type);
    {
        let mut count = shared.count.lock().unwrap();
        *count += 1;
        let exchange = Exchange {
            n: *count,
            work_order_id: shared.work_order_id.lock().unwrap().clone(),
            method: method.clone(),
            path: path.clone(),
            status,
            content_type: content_type.clone(),
            request_body: cut(&text(&body, &request_type), shared.max_body_chars),
            response_headers: headers.clone(),
            response_body: cut(&reply_text, shared.max_body_chars),
            response_chars: reply_text.chars().count(),
            response_sha256: sha256(&reply_text),
            duration_ms: (started.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0,
            time: now(),
        };
        shared.pending.lock().unwrap().push(exchange);
    }
    let mut response = Response::from_data(data).with_status_code(status);
    for (name, value) in headers {
        if let Ok(header) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response = response.with_header(header);
        }
    }
    let _ = request.respond(response);
}
