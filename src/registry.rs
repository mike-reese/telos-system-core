//! The registry: each slot, each form, each control value, each view, and the catalog derived
//! from them.
//!
//! A form exists when it is one entry here. Nothing else declares a form. Each slot has a
//! `null_form` and one standard form. The first value of each control is the one that makes no
//! model call and needs no login. A view exists when it is one entry of `VIEWS`, and `view
//! <name>` prints it.

use serde_json::{Value, json};

use crate::contract;
use crate::telemetry::measurements;
use crate::tools::{ClaudeCode, CodexCli, NO_AGENT};

pub const SYSTEM_NAME: &str = "telos-system-core";
pub const NULL_FORM: &str = "null_form";

/// One parameter of a form. Every parameter is a non-negative integer.
pub struct Param {
    pub name: &'static str,
    pub description: &'static str,
    pub example: u64,
}

pub struct FormSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub standard: bool,
    pub params: &'static [Param],
    pub uses_model: bool,
}

pub struct SlotSpec {
    pub name: &'static str,
    /// `learned` or `mechanical` for a step; `agent` for the slot of the inner loop.
    pub kind: &'static str,
    pub description: &'static str,
    pub forms: &'static [FormSpec],
}

impl SlotSpec {
    pub fn form(&self, name: &str) -> Option<&FormSpec> {
        self.forms.iter().find(|f| f.name == name)
    }
}

const fn null(description: &'static str) -> FormSpec {
    FormSpec {
        name: NULL_FORM,
        description,
        standard: false,
        params: &[],
        uses_model: false,
    }
}

const fn standard(
    name: &'static str,
    description: &'static str,
    params: &'static [Param],
    uses_model: bool,
) -> FormSpec {
    FormSpec {
        name,
        description,
        standard: true,
        params,
        uses_model,
    }
}

pub const SLOTS: &[SlotSpec] = &[
    SlotSpec {
        name: "capture",
        kind: "mechanical",
        description: "How the agent reaches the environment, and what of it is recorded.",
        forms: &[
            null("The agent gets the environment's own address. Nothing is recorded."),
            standard(
                "proxy",
                "A recording proxy in front of the environment. Each exchange becomes a record whose source is the environment.",
                &[],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "ingest",
        kind: "mechanical",
        description: "Each new input becomes information records with a source.",
        forms: &[
            null("Each input is one raw record, with no source."),
            standard(
                "envelope",
                "Records get a principal and a channel; the agent's report is split into its summary, each observation, and each capability.",
                &[],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "interpret",
        kind: "learned",
        description: "Records become typed parts.",
        forms: &[
            null("Each record is one part of kind unknown."),
            standard(
                "model",
                "One model call splits the records into observations, assertions, requests, constraints, capabilities, and artifacts.",
                &[],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "retain",
        kind: "mechanical",
        description: "What enters Knowledge.",
        forms: &[
            null("Nothing is kept; records and parts live for one pass."),
            standard(
                "dolt",
                "Records and parts are appended to Knowledge in Dolt, one commit per pass.",
                &[],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "truth_evidence",
        kind: "learned",
        description: "The current statements the new parts bear on.",
        forms: &[
            null("Every current statement."),
            standard(
                "model",
                "One model call links each new part to the statements it bears on; requests are always included.",
                &[],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "truth_judgment",
        kind: "learned",
        description: "A proposed change to the Truth.",
        forms: &[
            null("Each new part becomes one accepted statement, with no judgment."),
            standard(
                "model",
                "One model call proposes statements to add, supersede, dispute, or retire, each with its support.",
                &[],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "truth_commit",
        kind: "mechanical",
        description: "The change is checked and written as one revision.",
        forms: &[
            null("Every operation whose target exists is applied, with no rule."),
            standard(
                "validated",
                "Support must exist, targets must be current at the expected version, and a statement is accepted only with support from an observation, the environment, or the owner.",
                &[],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "decide",
        kind: "learned",
        description: "The route: done, one work order, or blocked.",
        forms: &[
            null("The first work order is the prompt itself; after one work result, done."),
            standard(
                "model",
                "One model call reads the Truth and writes the route and the work order, with its reason, done condition, action class, and confidence.",
                &[],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "confidence_gate",
        kind: "mechanical",
        description: "The decision is checked by rule.",
        forms: &[
            null("The decision passes as is."),
            standard(
                "threshold",
                "Done needs an accepted statement; an irreversible order below the confidence threshold becomes an investigation.",
                &[Param {
                    name: "max_refusals",
                    description: "Refusals of done in a row before the loop stops as blocked.",
                    example: 2,
                }],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "context_retrieve",
        kind: "learned",
        description: "Items that might govern the work order.",
        forms: &[
            null("Every current statement."),
            standard(
                "model",
                "One model call picks statements and Knowledge records; requests, constraints, and capabilities always come along.",
                &[],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "context_select",
        kind: "learned",
        description: "The items that govern the work.",
        forms: &[
            null("Every candidate."),
            standard(
                "model",
                "One model call labels each candidate governing or supporting; the labeled items go into the brief, and every item left out is listed.",
                &[],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "context_assemble",
        kind: "mechanical",
        description: "The brief the agent reads.",
        forms: &[
            null("The goal and the environment's address, nothing else."),
            standard(
                "structured",
                "The work order, the known statements, records inline and as files, what is not known, and the report format.",
                &[],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "agent_tools",
        kind: "agent",
        description: "The tools the agent gets from the system while it works.",
        forms: &[
            null("The agent gets no tools from the system: the plain agent."),
            standard(
                "knowledge",
                "Three tools on the store: read one item with its links, discover every item and link, and add a record of information.",
                &[],
                false,
            ),
        ],
    },
    SlotSpec {
        name: "agent_browser",
        kind: "agent",
        description: "The browser the agent gets from the system while it works.",
        forms: &[
            null("No browser starts, and the agent gets no browser tool."),
            standard(
                "chromium",
                "One Chromium kept open for the agent until the prompt ends, driven through Playwright's browser tool; every frame it paints is recorded.",
                &[],
                false,
            ),
        ],
    },
];

/// The views: pages the image prints with `view <name>` that draw the system's own records.
pub const VIEWS: &[(&str, &str, &str)] = &[
    (
        "loop",
        "The loop",
        "One pass as a ring of the twelve steps and the agent: the station that runs now, and each station's last record.",
    ),
    (
        "knowledge",
        "The knowledge graph",
        "Records, parts, statements, and work orders with their links: filled by the reads that chose them, ringed by every read and write.",
    ),
    (
        "browser",
        "The browser",
        "The agent's browser: its tabs and address, the newest frame of the page shown, and the browser tool calls beside it.",
    ),
    (
        "passes",
        "The passes",
        "Each loop pass as one column of its stations, with seconds and tokens; a click opens the pass's model calls, reads, and agent session underneath.",
    ),
];

/// The permitted values of each control. The first value of each is the one the catalog's
/// example uses: no agent, so no model call and no login.
pub const CONTROLS: &[(&str, &[(&str, &str)])] = &[
    (
        "agent_harness",
        &[
            (
                NO_AGENT,
                "No agent runs: the brief is written into the work order's directory.",
            ),
            (
                CodexCli::NAME,
                "codex-cli in its non-interactive mode, in the work order's directory.",
            ),
            (
                ClaudeCode::NAME,
                "claude-code in its print mode, in the work order's directory.",
            ),
        ],
    ),
    (
        "model_id",
        &[
            ("gpt-6-sol", "A model reached through codex-cli."),
            ("gpt-6.1-sol", "A model reached through codex-cli."),
            ("gpt-6-astra", "A model reached through codex-cli."),
            ("gpt-6-luna", "A model reached through codex-cli."),
            ("claude-opus-5-5", "A model reached through claude-code."),
            ("claude-fable-5-1", "A model reached through claude-code."),
            ("claude-sonnet-5", "A model reached through claude-code."),
        ],
    ),
    (
        "reasoning_effort",
        &[
            ("medium", "The middle reasoning effort."),
            ("low", "Less reasoning, faster."),
            ("high", "More reasoning, slower."),
        ],
    ),
];

pub fn slot(name: &str) -> Option<&'static SlotSpec> {
    SLOTS.iter().find(|s| s.name == name)
}

/// The agent tool that reaches a model.
pub fn tool_of_model(model_id: &str) -> Option<&'static str> {
    if model_id.starts_with("gpt-") {
        Some(CodexCli::NAME)
    } else if model_id.starts_with("claude-") {
        Some(ClaudeCode::NAME)
    } else {
        None
    }
}

/// The system catalog, derived from the registry at run time.
pub fn catalog() -> Value {
    json!({
        "contract_version": contract::version(),
        "system_name": SYSTEM_NAME,
        "system_version": env!("CARGO_PKG_VERSION"),
        "slots": SLOTS.iter().map(|s| json!({
            "name": s.name,
            "description": format!("{} ({})", s.description, s.kind),
            "forms": s.forms.iter().map(|f| json!({
                "name": f.name,
                "description": f.description,
                "standard": f.standard,
                "params": f.params.iter().map(|p| json!({
                    "name": p.name, "type": "integer", "description": p.description, "example": p.example,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "controls": CONTROLS.iter().map(|(control, values)| (
            control.to_string(),
            json!(values.iter().map(|(name, description)| json!({"name": name, "description": description})).collect::<Vec<_>>()),
        )).collect::<serde_json::Map<_, _>>(),
        "measurements": measurements(),
        "views": VIEWS.iter().map(|(name, title, description)| json!({
            "name": name, "title": title, "description": description,
        })).collect::<Vec<_>>(),
    })
}
