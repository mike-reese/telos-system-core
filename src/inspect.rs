//! `inspect`: what each step read, what the agent read, and the station report, from a file of
//! the records.
//!
//! The report follows the loop's own hierarchy: prompt, pass, step, work order, agent action, and
//! the object the action read. For each step it shows the form, the time, the tokens, what the
//! step read and what it produced. For each work order it shows what the brief offered and what
//! the agent opened: the brief's files (in the work order's brief directory), workspace files
//! (in the directory the agent works in), the environment, the web, and other files.
//!
//! The station report treats one pass as a line of thirteen stations: the twelve steps, then the
//! agent. Each station's row holds its seconds and tokens, what it read and what it made as one
//! count each, what it discarded, and, where the records show it, how much of its output the
//! next station took. Below the rows the report names the station with the most seconds, the
//! one with the most tokens, and the one with the most scrap for what it read. The counts come
//! from the keys each form writes in its `read` and `produced`; `flow` holds that mapping.
//!
//! Classification happens here, when the report is made, under a named rule version; nothing
//! classified is stored. Paths come from the commands the agent ran, so a read inside a script
//! the agent wrote is not seen; the proxy's exchanges count every request to the environment.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component as PathPart, Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};

pub const RULE_VERSION: &str = "read-class:2";
const READ_COMMANDS: &[&str] = &[
    "cat", "sed", "head", "tail", "less", "more", "rg", "grep", "ls", "wc", "awk", "bat", "jq",
    "file", "stat", "find", "tree", "diff", "sort", "uniq", "cut", "nl", "xxd", "od",
];
const PATTERN_FIRST: &[&str] = &["sed", "awk", "grep", "rg", "jq"];
const FETCH_COMMANDS: &[&str] = &["curl", "wget", "http", "httpie"];
const SCRIPT_COMMANDS: &[&str] = &[
    "node",
    "npx",
    "deno",
    "bash",
    "sh",
    "playwright",
    "cargo",
    "rustc",
];
const WRAPPERS: &[&str] = &["sudo", "command", "exec", "env", "timeout", "time", "nohup"];
const WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit", "file_change"];
pub const CLASSES: &[&str] = &[
    "brief",
    "workspace",
    "environment",
    "web",
    "system",
    "script",
    "write",
    "other",
];

/// One object an action used, and its class.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    /// `path` or `url`.
    pub kind: &'static str,
    pub reference: String,
    pub class: &'static str,
}

fn regex(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}

/// A path made absolute against `base`, with `.` and `..` resolved in the text.
fn normal(base: &Path, reference: &str) -> PathBuf {
    let joined = if Path::new(reference).is_absolute() {
        PathBuf::from(reference)
    } else {
        base.join(reference)
    };
    let mut parts: Vec<String> = vec![];
    for part in joined.components() {
        match part {
            PathPart::ParentDir => {
                parts.pop();
            }
            PathPart::Normal(name) => parts.push(name.to_string_lossy().into_owned()),
            _ => {}
        }
    }
    PathBuf::from(format!("/{}", parts.join("/")))
}

/// The class of one path, by the rule `read-class:2`. A relative path is taken from
/// `working_dir`, where the agent works. A path in `brief_dir`, the work order's brief
/// directory, is `brief`; one in the working directory is `workspace`; any other is `system`.
pub fn classify_path(reference: &str, working_dir: &str, brief_dir: &str) -> &'static str {
    let base = normal(Path::new("/"), working_dir);
    let path = normal(&base, reference);
    if !brief_dir.is_empty() && path.starts_with(normal(Path::new("/"), brief_dir)) {
        return "brief";
    }
    if base != Path::new("/") && path.starts_with(&base) {
        "workspace"
    } else {
        "system"
    }
}

pub fn classify_url(url: &str, local: &[String]) -> &'static str {
    static LOCALHOST: OnceLock<Regex> = OnceLock::new();
    if local.iter().any(|prefix| url.starts_with(prefix.as_str()))
        || regex(r"^https?://(localhost|127\.0\.0\.1)(:\d+)?", &LOCALHOST).is_match(url)
    {
        "environment"
    } else {
        "web"
    }
}

/// The paths and addresses a shell command reads, by the rule `read-class:2`.
pub fn reads_of_command(
    command: &str,
    working_dir: &str,
    brief_dir: &str,
    local: &[String],
) -> Vec<Read> {
    static SEGMENT: OnceLock<Regex> = OnceLock::new();
    static URL: OnceLock<Regex> = OnceLock::new();
    static ASSIGN: OnceLock<Regex> = OnceLock::new();
    static PATHLIKE: OnceLock<Regex> = OnceLock::new();
    let mut found = vec![];
    for segment in regex(r"\|\||&&|[|;\n]", &SEGMENT).split(command) {
        let tokens = shlex::split(segment.trim())
            .unwrap_or_else(|| segment.split_whitespace().map(str::to_string).collect());
        let mut tokens: &[String] = &tokens;
        while let Some(first) = tokens.first() {
            if WRAPPERS.contains(&first.as_str()) || regex(r"^\w+=", &ASSIGN).is_match(first) {
                tokens = &tokens[1..];
            } else {
                break;
            }
        }
        let Some(first) = tokens.first() else {
            continue;
        };
        let name = Path::new(first)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if FETCH_COMMANDS.contains(&name.as_str()) {
            for url in regex(r#"https?://[^\s'"<>)]+"#, &URL).find_iter(segment) {
                found.push(Read {
                    kind: "url",
                    reference: url.as_str().into(),
                    class: classify_url(url.as_str(), local),
                });
            }
            continue;
        }
        if SCRIPT_COMMANDS.contains(&name.as_str()) {
            found.push(Read {
                kind: "path",
                reference: tokens.join(" ").chars().take(200).collect(),
                class: "script",
            });
            continue;
        }
        if !READ_COMMANDS.contains(&name.as_str()) {
            continue;
        }
        let mut operands: Vec<&String> =
            tokens[1..].iter().filter(|a| !a.starts_with('-')).collect();
        if PATTERN_FIRST.contains(&name.as_str()) && !operands.is_empty() {
            operands.remove(0);
        }
        for operand in operands {
            if regex(r"^[\w./~-]+$", &PATHLIKE).is_match(operand)
                && (operand.contains('/') || operand.contains('.'))
            {
                found.push(Read {
                    kind: "path",
                    reference: operand.clone(),
                    class: classify_path(operand, working_dir, brief_dir),
                });
            }
        }
    }
    found
}

pub fn reads_of_action(
    action: &Value,
    working_dir: &str,
    brief_dir: &str,
    local: &[String],
) -> Vec<Read> {
    let tool = action["tool"].as_str().unwrap_or_default();
    let reference = action["reference"].as_str().unwrap_or_default().to_string();
    match tool {
        "shell" | "Bash" => reads_of_command(&reference, working_dir, brief_dir, local),
        "Read" | "NotebookRead" | "Grep" | "Glob" => {
            let class = classify_path(&reference, working_dir, brief_dir);
            vec![Read {
                kind: "path",
                reference,
                class,
            }]
        }
        "WebFetch" => {
            let class = classify_url(&reference, local);
            vec![Read {
                kind: "url",
                reference,
                class,
            }]
        }
        "WebSearch" | "web_search" => vec![Read {
            kind: "url",
            reference,
            class: "web",
        }],
        "message" | "reasoning" => vec![],
        t if WRITE_TOOLS.contains(&t) => vec![Read {
            kind: "path",
            reference,
            class: "write",
        }],
        _ => vec![Read {
            kind: "path",
            reference: reference.chars().take(200).collect(),
            class: "other",
        }],
    }
}

/// The records in a file of them, or in the `records.jsonl` of a directory. A last line that is
/// still being written is skipped.
pub fn read_records(path: &Path) -> std::io::Result<Vec<Value>> {
    let file = if path.is_dir() {
        path.join("records.jsonl")
    } else {
        path.to_path_buf()
    };
    let text = fs::read_to_string(file)?;
    let mut records = vec![];
    for line in text.lines() {
        match serde_json::from_str(line) {
            Ok(record) => records.push(record),
            Err(_) => break,
        }
    }
    Ok(records)
}

#[derive(Default)]
pub struct OrderView {
    pub order: Value,
    pub brief: Value,
    pub actions: Vec<Value>,
    pub exchanges: Vec<Value>,
    pub ended: Value,
}

#[derive(Default)]
pub struct PromptView {
    pub prompt_id: String,
    pub started: Value,
    pub ended: Value,
    pub steps: Vec<Value>,
    pub orders: Vec<(String, OrderView)>,
}

/// The records grouped by prompt, and within a prompt by work order.
pub fn views(records: &[Value]) -> Vec<PromptView> {
    let mut prompts: Vec<PromptView> = vec![];
    for record in records {
        let payload = &record["payload"];
        let Some(key) = payload["prompt_id"].as_str() else {
            continue;
        };
        let index = match prompts.iter().position(|p| p.prompt_id == key) {
            Some(index) => index,
            None => {
                prompts.push(PromptView {
                    prompt_id: key.into(),
                    ..PromptView::default()
                });
                prompts.len() - 1
            }
        };
        let view = &mut prompts[index];
        match record["event"].as_str().unwrap_or_default() {
            "prompt_started" => view.started = payload.clone(),
            "prompt_ended" => view.ended = payload.clone(),
            "step" => view.steps.push(payload.clone()),
            "work_order" => {
                let id = payload["work_order_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                view.orders.push((
                    id,
                    OrderView {
                        order: payload.clone(),
                        ..OrderView::default()
                    },
                ));
            }
            event @ ("brief" | "agent_action" | "agent_ended" | "exchange") => {
                let id = payload["work_order_id"].as_str().unwrap_or_default();
                let Some((_, order)) = view.orders.iter_mut().find(|(o, _)| o == id) else {
                    continue;
                };
                match event {
                    "brief" => order.brief = payload.clone(),
                    "agent_action" => order.actions.push(payload.clone()),
                    "agent_ended" => order.ended = payload.clone(),
                    _ => order.exchanges.push(payload.clone()),
                }
            }
            _ => {}
        }
    }
    prompts
}

pub fn order_summary(id: &str, order: &OrderView, local: &[String]) -> Value {
    let working_dir = order.order["working_directory"]
        .as_str()
        .unwrap_or_default();
    let brief_dir = order.order["brief_dir"].as_str().unwrap_or_default();
    let reads: Vec<Value> = order
        .actions
        .iter()
        .flat_map(|action| {
            reads_of_action(action, working_dir, brief_dir, local).into_iter().map(move |r| {
                json!({"action": action["n"], "tool": action["tool"], "kind": r.kind, "reference": r.reference, "class": r.class})
            })
        })
        .collect();
    let offered: Vec<String> = order.brief["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let opened: BTreeSet<String> = reads
        .iter()
        .filter(|r| r["class"] == "brief")
        .map(|r| {
            let reference = r["reference"].as_str().unwrap_or_default();
            reference
                .strip_prefix(&format!("{brief_dir}/"))
                .unwrap_or(reference)
                .trim_start_matches("./")
                .to_string()
        })
        .collect();
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    for action in &order.actions {
        *tools
            .entry(action["tool"].as_str().unwrap_or_default().to_string())
            .or_default() += 1;
    }
    let mut requests: BTreeMap<String, usize> = BTreeMap::new();
    for exchange in &order.exchanges {
        let request = format!(
            "{} {} → {}",
            text(&exchange["method"]),
            text(&exchange["path"]),
            exchange["status"]
        );
        *requests.entry(request).or_default() += 1;
    }
    let by_class: Map<String, Value> = CLASSES
        .iter()
        .map(|c| {
            (
                c.to_string(),
                json!(reads.iter().filter(|r| r["class"] == *c).count()),
            )
        })
        .collect();
    json!({
        "work_order_id": id,
        "goal": order.order["goal"],
        "action_class": order.order["action_class"],
        "confidence": order.order["confidence"],
        "brief": {"tokens": order.brief["tokens"], "items": order.brief["items"], "files": offered},
        "agent": {"agent": order.ended["agent"], "stop_reason": order.ended["stop_reason"], "actions": order.ended["actions"],
                  "duration_ms": order.ended["duration_ms"], "usage": order.ended["usage"]},
        "tools": tools,
        "reads_by_class": by_class,
        "brief_files_opened": offered.iter().filter(|f| opened.contains(*f)).collect::<Vec<_>>(),
        "brief_files_not_opened": offered.iter().filter(|f| !opened.contains(*f)).collect::<Vec<_>>(),
        "environment_requests": order.exchanges.len(),
        "requests": requests,
        "reads": reads,
    })
}

/// One station of a pass: a step, or the agent. What it read and what it made, as one count
/// each; what it discarded; and, where the records show it, how much of its output the next
/// station took, as `(count, of)`.
struct Station {
    station: String,
    form: String,
    seconds: Option<f64>,
    tokens: Option<u64>,
    input: Option<u64>,
    output: Option<u64>,
    scrap: u64,
    used: Option<(u64, u64)>,
}

impl Station {
    fn to_json(&self) -> Value {
        json!({
            "station": self.station, "form": self.form, "seconds": self.seconds, "tokens": self.tokens,
            "in": self.input, "out": self.output, "scrap": self.scrap,
            "used": self.used.map(|(count, of)| json!({"count": count, "of": of})),
        })
    }
}

fn len(value: &Value) -> u64 {
    value.as_array().map_or(0, |a| a.len() as u64)
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// What one step read and made, as one count each, and what it discarded, from the keys its
/// form writes in `read` and `produced`: ids in a list are counted, an integer count is taken
/// as it is. The two forms of each step write the same keys; the model forms add some.
///
/// | step | in | out | scrap |
/// | --- | --- | --- | --- |
/// | capture | none: `read` holds only addresses | `exchanges` | none |
/// | ingest | `inputs` | `record_ids` | none |
/// | interpret | `record_ids` + `not_interpreted` (model) | `component_ids` | `not_interpreted` (model) |
/// | retain | `record_ids` + `component_ids` | `kept` | none |
/// | truth_evidence | `component_ids` + `statement_ids` | `statement_ids` | none |
/// | truth_judgment | `component_ids` + `statement_ids` | `operations` | none |
/// | truth_commit | `operations` (the `component_ids` are the support it looked up) | `applied` | `rejected` + `downgraded` |
/// | decide | `statement_ids` + `orders` | one decision (`route`) | none |
/// | confidence_gate | one decision (`route`) | one decision (`route`) | `changed` (1 when true) |
/// | context_retrieve | `statement_ids` + `record_ids` | `item_ids` | none |
/// | context_select | `item_ids` | `governing` + `supporting` | `excluded` |
/// | context_assemble | `item_ids` | `items` | none |
///
/// Every step adds to its scrap each model call whose reply failed: a `calls` entry with an
/// `error`. A null form makes no call, so that is zero for it.
fn flow(step: &Value) -> (Option<u64>, Option<u64>, u64) {
    let (read, made) = (&step["read"], &step["produced"]);
    let failed = step["calls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|call| !call["error"].is_null())
        .count() as u64;
    let one = |value: &Value| Some(u64::from(value["route"].is_string()));
    let (input, output, scrap) = match step["step"].as_str().unwrap_or_default() {
        "capture" => (None, Some(count(&made["exchanges"])), 0),
        "ingest" => (
            Some(len(&read["inputs"])),
            Some(len(&made["record_ids"])),
            0,
        ),
        "interpret" => (
            Some(len(&read["record_ids"]) + len(&read["not_interpreted"])),
            Some(len(&made["component_ids"])),
            len(&read["not_interpreted"]),
        ),
        "retain" => (
            Some(len(&read["record_ids"]) + len(&read["component_ids"])),
            Some(count(&made["kept"])),
            0,
        ),
        "truth_evidence" => (
            Some(len(&read["component_ids"]) + len(&read["statement_ids"])),
            Some(len(&made["statement_ids"])),
            0,
        ),
        "truth_judgment" => (
            Some(len(&read["component_ids"]) + len(&read["statement_ids"])),
            Some(count(&made["operations"])),
            0,
        ),
        "truth_commit" => (
            Some(count(&read["operations"])),
            Some(len(&made["applied"])),
            len(&made["rejected"]) + count(&made["downgraded"]),
        ),
        "decide" => (
            Some(len(&read["statement_ids"]) + count(&read["orders"])),
            one(made),
            0,
        ),
        "confidence_gate" => (one(read), one(made), u64::from(made["changed"] == true)),
        "context_retrieve" => (
            Some(len(&read["statement_ids"]) + len(&read["record_ids"])),
            Some(len(&made["item_ids"])),
            0,
        ),
        "context_select" => (
            Some(len(&read["item_ids"])),
            Some(len(&made["governing"]) + len(&made["supporting"])),
            len(&made["excluded"]),
        ),
        "context_assemble" => (Some(len(&read["item_ids"])), Some(len(&made["items"])), 0),
        _ => (None, None, 0),
    };
    (input, output, scrap + failed)
}

/// How much of one station's output the next station took, where the records show it:
/// context_assemble, the brief files the agent opened out of the files offered;
/// context_retrieve, the items context_select selected out of the items retrieved; decide, the
/// statements the work order cites out of the current statements; truth_judgment, the
/// operations truth_commit applied out of the operations proposed. None otherwise, and None
/// when the output was empty.
fn used(name: &str, steps: &[&Value], order: Option<(&OrderView, &Value)>) -> Option<(u64, u64)> {
    let step = |name: &str| steps.iter().find(|s| s["step"] == name);
    let of = |count: u64, of: u64| (of > 0).then_some((count, of));
    match name {
        "truth_judgment" => of(
            len(&step("truth_commit")?["produced"]["applied"]),
            count(&step("truth_judgment")?["produced"]["operations"]),
        ),
        "decide" => {
            let (view, _) = order?;
            of(
                len(&view.order["reason"]),
                len(&step("decide")?["read"]["statement_ids"]),
            )
        }
        "context_retrieve" => {
            let selected = &step("context_select")?["produced"];
            of(
                len(&selected["governing"]) + len(&selected["supporting"]),
                len(&step("context_retrieve")?["produced"]["item_ids"]),
            )
        }
        "context_assemble" => {
            let (view, summary) = order?;
            of(
                len(&summary["brief_files_opened"]),
                len(&view.brief["files"]),
            )
        }
        _ => None,
    }
}

/// The stations of one pass, in loop order, the agent last. `order` is the work order the pass
/// issued, with its summary, when it issued one: then the agent ran.
fn stations(steps: &[&Value], order: Option<(&OrderView, &Value)>) -> Vec<Station> {
    let mut stations: Vec<Station> = steps
        .iter()
        .map(|step| {
            let (input, output, scrap) = flow(step);
            let name = text(&step["step"]);
            Station {
                used: used(&name, steps, order),
                station: name,
                form: text(&step["form"]),
                seconds: step["duration_ms"].as_f64().map(|ms| ms / 1000.0),
                tokens: step["usage"]["total_tokens"].as_u64(),
                input,
                output,
                scrap,
            }
        })
        .collect();
    if let Some((view, _)) = order {
        let ended = &view.ended;
        stations.push(Station {
            station: "agent".into(),
            form: text(&ended["agent"]),
            seconds: ended["duration_ms"].as_f64().map(|ms| ms / 1000.0),
            tokens: ended["usage"]["total_tokens"].as_u64(),
            input: view
                .brief
                .is_object()
                .then(|| len(&view.brief["items"]) + len(&view.brief["files"])),
            output: ended["actions"].as_u64(),
            scrap: 0,
            used: None,
        });
    }
    stations
}

/// The station with the largest value, and that value's share of the pass's total. None when
/// the total is zero. The first station in loop order wins a tie.
fn most(stations: &[Station], value: impl Fn(&Station) -> f64) -> Option<(&Station, f64)> {
    let total: f64 = stations.iter().map(&value).sum();
    if total <= 0.0 {
        return None;
    }
    let mut top = stations.first()?;
    for station in stations {
        if value(station) > value(top) {
            top = station;
        }
    }
    Some((top, round3(value(top) / total)))
}

/// The station with the highest scrap relative to what it read. None when every scrap is zero.
/// A station whose `in` is unknown or zero ranks below any station with a share; then the
/// larger scrap wins, and the first in loop order wins a tie.
fn most_scrap(stations: &[Station]) -> Option<Value> {
    let share = |s: &Station| {
        s.input
            .filter(|i| *i > 0)
            .map(|i| s.scrap as f64 / i as f64)
    };
    let mut top: Option<&Station> = None;
    for station in stations.iter().filter(|s| s.scrap > 0) {
        if top.is_none_or(|t| (share(station), station.scrap) > (share(t), t.scrap)) {
            top = Some(station);
        }
    }
    top.map(|s| json!({"station": s.station, "value": s.scrap, "share": share(s).map(round3)}))
}

/// The station report of one pass: one row per station, and the three that stand out.
fn pass_line(steps: &[&Value], order: Option<(&OrderView, &Value)>) -> Value {
    let stations = stations(steps, order);
    let seconds = most(&stations, |s| s.seconds.unwrap_or(0.0))
        .map(|(s, share)| json!({"station": s.station, "value": s.seconds, "share": share}));
    let tokens = most(&stations, |s| s.tokens.unwrap_or(0) as f64)
        .map(|(s, share)| json!({"station": s.station, "value": s.tokens, "share": share}));
    json!({
        "stations": stations.iter().map(Station::to_json).collect::<Vec<_>>(),
        "most_seconds": seconds,
        "most_tokens": tokens,
        "most_scrap": most_scrap(&stations),
    })
}

pub fn prompt_summary(view: &PromptView) -> Value {
    let local: Vec<String> = ["environment_url", "agent_url"]
        .iter()
        .filter_map(|k| view.started[*k].as_str().map(str::to_string))
        .collect();
    let orders: Vec<Value> = view
        .orders
        .iter()
        .map(|(id, order)| order_summary(id, order, &local))
        .collect();
    let mut passes: BTreeMap<i64, Vec<&Value>> = BTreeMap::new();
    for step in &view.steps {
        passes
            .entry(step["pass"].as_i64().unwrap_or(0))
            .or_default()
            .push(step);
    }
    let steps_of = |steps: &[&Value]| -> Vec<Value> {
        steps.iter().map(|step| json!({
            "step": step["step"], "form": step["form"], "duration_ms": step["duration_ms"],
            "tokens": step["usage"]["total_tokens"], "calls": step["calls"].as_array().map_or(0, Vec::len),
            "read": step["read"], "produced": step["produced"], "error": step["error"],
        })).collect()
    };
    let line: Map<String, Value> = passes
        .iter()
        .map(|(n, steps)| {
            let order = view
                .orders
                .iter()
                .zip(&orders)
                .find(|((_, order), _)| order.order["pass"].as_i64() == Some(*n))
                .map(|((_, order), summary)| (order, summary));
            (n.to_string(), pass_line(steps, order))
        })
        .collect();
    let ended: Map<String, Value> = [
        "status",
        "stop_reason",
        "detail",
        "passes",
        "work_orders",
        "tokens",
        "loop_tokens",
        "agent_tokens",
        "seconds",
    ]
    .iter()
    .map(|k| (k.to_string(), view.ended[*k].clone()))
    .collect();
    json!({
        "rule_version": RULE_VERSION,
        "prompt_id": view.prompt_id,
        "task": view.started["task"],
        "forms": view.started["forms"],
        "controls": view.started["controls"],
        "ended": ended,
        "passes": passes.iter().map(|(n, steps)| (n.to_string(), json!(steps_of(steps)))).collect::<Map<_, _>>(),
        "line": line,
        "work_orders": orders,
    })
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "-".into(),
        other => other.to_string(),
    }
}

/// A short account of one value: lists by their length, objects by their keys.
fn brief_value(value: &Value) -> String {
    match value {
        Value::Array(items) => items.len().to_string(),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{k} {}", brief_value(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => {
            let t = text(other);
            if t.chars().count() <= 40 {
                t
            } else {
                format!("{}…", t.chars().take(40).collect::<String>())
            }
        }
    }
}

fn line(values: &Value) -> String {
    match values.as_object() {
        Some(map) if !map.is_empty() => map
            .iter()
            .map(|(k, v)| format!("{k} {}", brief_value(v)))
            .collect::<Vec<_>>()
            .join(", "),
        _ => "-".into(),
    }
}

fn thousands(value: &Value) -> String {
    let Some(n) = value.as_u64().or_else(|| value.as_f64().map(|f| f as u64)) else {
        return "-".into();
    };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn percent(value: &Value) -> String {
    value
        .as_f64()
        .map_or("-".into(), |v| format!("{:.0}%", v * 100.0))
}

/// The station table of one pass, and the three stations that stand out.
fn station_lines(line: &Value) -> Vec<String> {
    let mut out = vec![format!(
        "  {:<17} {:<11} {:>7} {:>9} {:>5} {:>5} {:>5}  used",
        "station", "form", "s", "tokens", "in", "out", "scrap"
    )];
    for s in line["stations"].as_array().into_iter().flatten() {
        let seconds = s["seconds"]
            .as_f64()
            .map_or("-".into(), |v| format!("{v:.2}"));
        let used = match (s["used"]["count"].as_u64(), s["used"]["of"].as_u64()) {
            (Some(count), Some(of)) => format!("{count}/{of}"),
            _ => "-".into(),
        };
        out.push(format!(
            "  {:<17} {:<11} {seconds:>7} {:>9} {:>5} {:>5} {:>5}  {used}",
            text(&s["station"]),
            text(&s["form"]),
            thousands(&s["tokens"]),
            text(&s["in"]),
            text(&s["out"]),
            text(&s["scrap"])
        ));
    }
    if let Some(m) = line["most_seconds"].as_object() {
        out.push(format!(
            "  most seconds: {} {:.2} s ({} of the pass)",
            text(&m["station"]),
            m["value"].as_f64().unwrap_or(0.0),
            percent(&m["share"])
        ));
    }
    if let Some(m) = line["most_tokens"].as_object() {
        out.push(format!(
            "  most tokens: {} {} ({} of the pass)",
            text(&m["station"]),
            thousands(&m["value"]),
            percent(&m["share"])
        ));
    }
    if let Some(m) = line["most_scrap"].as_object() {
        let share = if m["share"].is_null() {
            String::new()
        } else {
            format!(" ({} of what it read)", percent(&m["share"]))
        };
        out.push(format!(
            "  most scrap: {} {}{share}",
            text(&m["station"]),
            text(&m["value"])
        ));
    }
    out
}

/// The text report of one prompt.
pub fn report(summary: &Value, show_reads: bool) -> String {
    let ended = &summary["ended"];
    let mut out = vec![
        format!(
            "Prompt {} · {} ({}) · {} passes · {} work orders",
            text(&summary["prompt_id"]),
            text(&ended["status"]),
            text(&ended["stop_reason"]),
            text(&ended["passes"]),
            text(&ended["work_orders"])
        ),
        format!("Task: {}", text(&summary["task"])),
        format!("Rule: {}", text(&summary["rule_version"])),
    ];
    if ended["tokens"].is_object() {
        out.push(format!(
            "Tokens: total {} (loop {} · agent {}) · cached input {}",
            thousands(&ended["tokens"]["total_tokens"]),
            thousands(&ended["loop_tokens"]),
            thousands(&ended["agent_tokens"]),
            thousands(&ended["tokens"]["cached_input_tokens"])
        ));
    }
    if let Some(seconds) = ended["seconds"].as_object() {
        let mut busy: Vec<(&String, f64)> = seconds
            .iter()
            .map(|(k, v)| (k, v.as_f64().unwrap_or(0.0)))
            .filter(|(_, v)| *v > 0.0)
            .collect();
        busy.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.push(format!(
            "Seconds: {}",
            busy.iter()
                .map(|(k, v)| format!("{k} {v:.1}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for (n, steps) in summary["passes"].as_object().into_iter().flatten() {
        out.push(String::new());
        out.push(format!("Pass {n}"));
        out.push(format!(
            "  {:<17} {:<11} {:>7} {:>9}  read → produced",
            "step", "form", "s", "tokens"
        ));
        for s in steps.as_array().into_iter().flatten() {
            let tokens = if s["calls"].as_u64().unwrap_or(0) > 0 {
                thousands(&s["tokens"])
            } else {
                "-".into()
            };
            let seconds = s["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0;
            let error = if s["error"].is_null() {
                String::new()
            } else {
                format!("  ERROR {}", text(&s["error"]))
            };
            out.push(format!(
                "  {:<17} {:<11} {seconds:>7.2} {tokens:>9}  {} → {}{error}",
                text(&s["step"]),
                text(&s["form"]),
                line(&s["read"]),
                line(&s["produced"])
            ));
        }
        out.push(String::new());
        out.extend(station_lines(&summary["line"][n]));
    }
    for order in summary["work_orders"].as_array().into_iter().flatten() {
        let agent = &order["agent"];
        let items = order["brief"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let listed: Vec<String> = items.iter().take(12).map(text).collect();
        let joined = |key: &str| {
            let list: Vec<String> = order[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            if list.is_empty() {
                "-".into()
            } else {
                list.join(", ")
            }
        };
        out.push(String::new());
        out.push(format!(
            "Work order {} · {} · confidence {}",
            text(&order["work_order_id"]),
            text(&order["action_class"]),
            text(&order["confidence"])
        ));
        out.push(format!("  goal: {}", text(&order["goal"])));
        out.push(format!(
            "  brief: {} tokens · {} items [{}]",
            text(&order["brief"]["tokens"]),
            items.len(),
            listed.join(", ")
        ));
        out.push(format!(
            "  agent: {} · {} · {} actions · {} tokens · {:.1} s",
            text(&agent["agent"]),
            text(&agent["stop_reason"]),
            text(&agent["actions"]),
            thousands(&agent["usage"]["total_tokens"]),
            agent["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0
        ));
        let tools: Vec<String> = order["tools"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| format!("{k} {v}"))
            .collect();
        out.push(format!("  tools: {}", tools.join(", ")));
        let reads: Vec<String> = order["reads_by_class"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| v.as_u64().unwrap_or(0) > 0)
            .map(|(k, v)| format!("{k} {v}"))
            .collect();
        out.push(format!("  reads: {}", reads.join(", ")));
        out.push(format!(
            "  brief files opened: {}; not opened: {}",
            joined("brief_files_opened"),
            joined("brief_files_not_opened")
        ));
        out.push(format!(
            "  environment requests through the proxy: {}",
            text(&order["environment_requests"])
        ));
        for (request, count) in order["requests"].as_object().into_iter().flatten().take(15) {
            out.push(format!("    {:>4} × {request}", text(count)));
        }
        if show_reads {
            for r in order["reads"].as_array().into_iter().flatten() {
                out.push(format!(
                    "    #{:<5} {:<11} {:<10} {}",
                    text(&r["action"]),
                    text(&r["class"]),
                    text(&r["tool"]),
                    text(&r["reference"])
                ));
            }
        }
    }
    out.join("\n")
}

/// The exact prompts and replies of one step's model calls.
pub fn step_calls(view: &PromptView, pass: i64, step: &str) -> String {
    let mut out = vec![];
    for s in view
        .steps
        .iter()
        .filter(|s| s["pass"].as_i64() == Some(pass) && s["step"] == step)
    {
        out.push(format!(
            "Pass {pass} · {step} · {} · read {}",
            text(&s["form"]),
            s["read"]
        ));
        let calls = s["calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            out.push("(no model call)".into());
        }
        for (n, call) in calls.iter().enumerate() {
            let error = if call["error"].is_null() {
                String::new()
            } else {
                format!(" · {}", text(&call["error"]))
            };
            out.push(format!(
                "--- call {} · {} tokens · {:.1} s{error}",
                n + 1,
                thousands(&call["usage"]["total_tokens"]),
                call["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0
            ));
            out.extend([
                "PROMPT:".to_string(),
                text(&call["prompt"]),
                "REPLY:".into(),
                text(&call["reply"]),
            ]);
        }
        out.push(format!(
            "PRODUCED: {}",
            serde_json::to_string_pretty(&s["produced"]).unwrap()
        ));
    }
    if out.is_empty() {
        format!("no step {step} in pass {pass}")
    } else {
        out.join("\n")
    }
}

/// The `inspect` command. Its report is its output on stdout: it runs apart from `serve`.
#[allow(clippy::disallowed_macros)]
pub fn command(
    path: &Path,
    pass: Option<i64>,
    step: Option<&str>,
    show_reads: bool,
    as_json: bool,
) -> ExitCode {
    let records = match read_records(path) {
        Ok(records) => records,
        Err(error) => {
            eprintln!("inspect: {}: {error}", path.display());
            return ExitCode::from(2);
        }
    };
    let views = views(&records);
    if views.is_empty() {
        println!("no prompt in these records");
        return ExitCode::from(1);
    }
    match (pass, step) {
        (Some(pass), Some(step)) => {
            for view in &views {
                println!("{}", step_calls(view, pass, step));
            }
            ExitCode::SUCCESS
        }
        (None, None) => {
            let summaries: Vec<Value> = views.iter().map(prompt_summary).collect();
            if as_json {
                println!("{}", serde_json::to_string_pretty(&summaries).unwrap());
            } else {
                println!(
                    "{}",
                    summaries
                        .iter()
                        .map(|s| report(s, show_reads))
                        .collect::<Vec<_>>()
                        .join("\n\n")
                );
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("inspect: --pass and --step go together");
            ExitCode::from(2)
        }
    }
}
