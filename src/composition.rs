//! The composition root. Only `build_system` reads the configuration. It has no hidden default.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;

use crate::agent::Agent;
use crate::capture::{Capture, CaptureProxy, NoCapture};
use crate::contract;
use crate::errors::{BuildError, LoopEnd, Result};
use crate::model::{ModelClient, NO_AGENT};
use crate::registry::{CONTROLS, FormSpec, SLOTS, slot, tool_of_model};
use crate::steps::context::{
    ModelRetrieve, ModelSelect, NullAssemble, NullRetrieve, NullSelect, StructuredAssemble,
};
use crate::steps::decide::{ModelDecide, NullDecide, NullGate, ThresholdGate};
use crate::steps::ingest::{EnvelopeIngest, NullIngest};
use crate::steps::interpret::{ModelInterpret, NullInterpret};
use crate::steps::retain::{DoltRetain, NullRetain};
use crate::steps::truth::{Commit, ModelEvidence, ModelJudgment, NullEvidence, NullJudgment};
use crate::steps::{
    Assemble, Decide, Gate, Ids, Ingest, Interpret, Retain, Retrieve, Select, TruthCommit,
    TruthEvidence, TruthJudgment,
};
use crate::store::Store;
use crate::telemetry::Recorder;

/// `limits.time_limit_s` for one prompt, counted from its start.
pub struct Deadline {
    time_limit_s: f64,
    started: Mutex<Instant>,
}

impl Deadline {
    pub fn new(time_limit_s: f64) -> Self {
        Deadline {
            time_limit_s,
            started: Mutex::new(Instant::now()),
        }
    }

    pub fn start(&self) {
        *self.started.lock().unwrap() = Instant::now();
    }

    pub fn left(&self) -> f64 {
        self.time_limit_s - self.started.lock().unwrap().elapsed().as_secs_f64()
    }

    /// The time left, or the end of the loop when none is left.
    pub fn check(&self) -> Result<f64> {
        let left = self.left();
        if left <= 0.0 {
            return Err(LoopEnd::stopped(
                "time_limit",
                format!("limits.time_limit_s = {}", self.time_limit_s),
            ));
        }
        Ok(left)
    }
}

/// The chosen form of each slot.
pub struct Forms {
    pub capture: Box<dyn Capture>,
    pub ingest: Box<dyn Ingest>,
    pub interpret: Box<dyn Interpret>,
    pub retain: Box<dyn Retain>,
    pub truth_evidence: Box<dyn TruthEvidence>,
    pub truth_judgment: Box<dyn TruthJudgment>,
    pub truth_commit: Box<dyn TruthCommit>,
    pub decide: Box<dyn Decide>,
    pub confidence_gate: Box<dyn Gate>,
    pub context_retrieve: Box<dyn Retrieve>,
    pub context_select: Box<dyn Select>,
    pub context_assemble: Box<dyn Assemble>,
}

/// The running counts of the process, for the measurements.
#[derive(Default)]
pub struct Counts {
    pub values: HashMap<&'static str, u64>,
}

impl Counts {
    pub fn add(&mut self, name: &'static str, by: u64) -> u64 {
        let value = self.values.entry(name).or_insert(0);
        *value += by;
        *value
    }
}

/// The built system: the forms, the store, the recorder, and the agent.
pub struct System {
    pub configuration: Value,
    pub forms: Forms,
    pub form_names: BTreeMap<String, String>,
    pub store: Arc<Store>,
    pub recorder: Arc<Recorder>,
    pub agent: Agent,
    pub ids: Arc<Ids>,
    pub deadline: Arc<Deadline>,
    pub workspace_dir: PathBuf,
    pub telemetry_dir: PathBuf,
    pub environment_url: String,
    pub commit: String,
    pub work_orders: Mutex<u64>,
    pub counts: Mutex<Counts>,
    _scratch: tempfile::TempDir,
}

impl System {
    pub fn threshold(&self) -> f64 {
        self.configuration["limits"]["confidence_threshold"]
            .as_f64()
            .unwrap_or(1.0)
    }

    /// The address the agent is given: the proxy's, or the environment's own.
    pub fn agent_url(&self) -> String {
        self.forms.capture.url()
    }

    pub fn form(&self, slot: &str) -> &str {
        self.form_names
            .get(slot)
            .map(String::as_str)
            .unwrap_or_default()
    }

    pub fn close(&self) {
        self.forms.capture.close();
        self.store.close();
    }
}

fn param(configuration: &Value, slot: &str, name: &str) -> usize {
    configuration["slots"][slot]["params"][name]
        .as_u64()
        .unwrap_or(0) as usize
}

/// Check the configuration against the contract and the registry. Return the chosen forms.
pub fn check_configuration(
    configuration: &Value,
) -> std::result::Result<BTreeMap<String, &'static FormSpec>, BuildError> {
    contract::validate("configuration", configuration)
        .map_err(|e| BuildError(format!("the configuration does not validate: {e}")))?;
    let controls = &configuration["controls"];
    if configuration["model"]["id"] != controls["model_id"] {
        return Err(BuildError(
            "model.id must be equal to controls.model_id".into(),
        ));
    }
    if configuration["start_state"] != "empty" {
        return Err(BuildError(
            "start_state must be `empty`; snapshots are not built".into(),
        ));
    }
    for (control, values) in CONTROLS {
        let given = controls[*control].as_str().unwrap_or_default();
        if !values.iter().any(|(name, _)| *name == given) {
            let names: Vec<&str> = values.iter().map(|(n, _)| *n).collect();
            return Err(BuildError(format!(
                "controls.{control}: {given:?} is not one of {names:?}"
            )));
        }
    }
    let given = configuration["slots"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let missing: Vec<&str> = SLOTS
        .iter()
        .map(|s| s.name)
        .filter(|n| !given.contains_key(*n))
        .collect();
    let unknown: Vec<&String> = given.keys().filter(|n| slot(n).is_none()).collect();
    if !missing.is_empty() || !unknown.is_empty() {
        return Err(BuildError(format!(
            "configuration.slots: missing {missing:?}, unknown {unknown:?}"
        )));
    }
    let mut chosen = BTreeMap::new();
    for spec in SLOTS {
        let entry = &given[spec.name];
        let name = entry["form"].as_str().unwrap_or_default();
        let Some(form) = spec.form(name) else {
            return Err(BuildError(format!(
                "slot {:?}: unknown form {name:?}",
                spec.name
            )));
        };
        let params = entry["params"].as_object().cloned().unwrap_or_default();
        let declared: Vec<&str> = form.params.iter().map(|p| p.name).collect();
        let mut keys: Vec<&str> = params.keys().map(String::as_str).collect();
        keys.sort();
        let mut wanted = declared.clone();
        wanted.sort();
        if keys != wanted {
            return Err(BuildError(format!(
                "slot {:?}, form {name:?}: params must be {wanted:?}",
                spec.name
            )));
        }
        for (key, value) in &params {
            if value.as_u64().is_none() {
                return Err(BuildError(format!(
                    "slot {:?}: param {key:?} must be a non-negative integer",
                    spec.name
                )));
            }
        }
        chosen.insert(spec.name.to_string(), form);
    }
    let tool = controls["agent_harness"].as_str().unwrap_or_default();
    let uses_model: Vec<&String> = chosen
        .iter()
        .filter(|(_, f)| f.uses_model)
        .map(|(n, _)| n)
        .collect();
    if tool == NO_AGENT && !uses_model.is_empty() {
        return Err(BuildError(format!(
            "the forms of {uses_model:?} call a model; agent_harness `none` has none"
        )));
    }
    let model = controls["model_id"].as_str().unwrap_or_default();
    if tool != NO_AGENT && tool_of_model(model) != Some(tool) {
        return Err(BuildError(format!(
            "model {model:?} is not reached through {tool:?}"
        )));
    }
    Ok(chosen)
}

/// Build the system once, at start. A configuration that does not build starts nothing.
pub fn build_system(
    configuration: Value,
    telemetry_dir: &Path,
    workspace_dir: &Path,
    environment_url: &str,
    key: &str,
    commit: &str,
    sandbox: &str,
) -> std::result::Result<System, BuildError> {
    let chosen = check_configuration(&configuration)?;
    let controls = &configuration["controls"];
    let text = |name: &str| controls[name].as_str().unwrap_or_default().to_string();
    let scratch = tempfile::Builder::new()
        .prefix("telos-system-core-")
        .tempdir()
        .map_err(|e| BuildError(e.to_string()))?;
    let store = Arc::new(
        Store::open(&scratch.path().join("store")).map_err(|e| BuildError(e.to_string()))?,
    );
    let client = Arc::new(ModelClient {
        agent_harness: text("agent_harness"),
        model_id: text("model_id"),
        reasoning_effort: text("reasoning_effort"),
        scratch_root: scratch.path().to_path_buf(),
        sandbox: sandbox.to_string(),
    });
    let ids = Arc::new(Ids::default());
    let form = |slot: &str| chosen[slot].name;
    let c = &configuration;
    let capture: Box<dyn Capture> = match form("capture") {
        "proxy" => Box::new(
            CaptureProxy::start(environment_url, param(c, "capture", "max_body_chars"))
                .map_err(|e| BuildError(format!("the capture proxy did not start: {e}")))?,
        ),
        _ => Box::new(NoCapture {
            environment_url: environment_url.to_string(),
        }),
    };
    let forms = Forms {
        capture,
        ingest: match form("ingest") {
            "envelope" => Box::new(EnvelopeIngest {
                ids: ids.clone(),
                max_evidence_chars: param(c, "ingest", "max_evidence_chars"),
            }),
            _ => Box::new(NullIngest { ids: ids.clone() }),
        },
        interpret: match form("interpret") {
            "model" => Box::new(ModelInterpret {
                ids: ids.clone(),
                client: client.clone(),
                max_record_chars: param(c, "interpret", "max_record_chars"),
                max_batch_chars: param(c, "interpret", "max_batch_chars"),
            }),
            _ => Box::new(NullInterpret { ids: ids.clone() }),
        },
        retain: match form("retain") {
            "dolt" => Box::new(DoltRetain {
                store: store.clone(),
            }),
            _ => Box::new(NullRetain {
                store: store.clone(),
            }),
        },
        truth_evidence: match form("truth_evidence") {
            "model" => Box::new(ModelEvidence {
                client: client.clone(),
                max_statement_chars: param(c, "truth_evidence", "max_statement_chars"),
            }),
            _ => Box::new(NullEvidence),
        },
        truth_judgment: match form("truth_judgment") {
            "model" => Box::new(ModelJudgment {
                client: client.clone(),
                max_part_chars: param(c, "truth_judgment", "max_part_chars"),
            }),
            _ => Box::new(NullJudgment),
        },
        truth_commit: Box::new(Commit {
            ids: ids.clone(),
            store: store.clone(),
            validated: form("truth_commit") == "validated",
        }),
        decide: match form("decide") {
            "model" => Box::new(ModelDecide {
                client: client.clone(),
            }),
            _ => Box::new(NullDecide),
        },
        confidence_gate: match form("confidence_gate") {
            "threshold" => Box::new(ThresholdGate {
                max_refusals: param(c, "confidence_gate", "max_refusals"),
            }),
            _ => Box::new(NullGate),
        },
        context_retrieve: match form("context_retrieve") {
            "model" => Box::new(ModelRetrieve {
                client: client.clone(),
                store: store.clone(),
                max_label_chars: param(c, "context_retrieve", "max_label_chars"),
            }),
            _ => Box::new(NullRetrieve),
        },
        context_select: match form("context_select") {
            "model" => Box::new(ModelSelect {
                client: client.clone(),
                token_budget: param(c, "context_select", "token_budget"),
                max_item_chars: param(c, "context_select", "max_item_chars"),
            }),
            _ => Box::new(NullSelect),
        },
        context_assemble: match form("context_assemble") {
            "structured" => Box::new(StructuredAssemble {
                max_inline_chars: param(c, "context_assemble", "max_inline_chars"),
            }),
            _ => Box::new(NullAssemble),
        },
    };
    let recorder =
        Arc::new(Recorder::open(telemetry_dir, key).map_err(|e| BuildError(e.to_string()))?);
    let time_limit = configuration["limits"]["time_limit_s"]
        .as_f64()
        .unwrap_or(0.0);
    Ok(System {
        agent: Agent::new(
            &text("agent_harness"),
            &text("model_id"),
            &text("reasoning_effort"),
            sandbox,
        ),
        form_names: chosen
            .iter()
            .map(|(slot, f)| (slot.clone(), f.name.to_string()))
            .collect(),
        configuration,
        forms,
        store,
        recorder,
        ids,
        deadline: Arc::new(Deadline::new(time_limit)),
        workspace_dir: workspace_dir.to_path_buf(),
        telemetry_dir: telemetry_dir.to_path_buf(),
        environment_url: environment_url.to_string(),
        commit: commit.to_string(),
        work_orders: Mutex::new(0),
        counts: Mutex::new(Counts::default()),
        _scratch: scratch,
    })
}
