//! The registry: each slot, each form, each control value, and the catalog derived from them.
//!
//! A form exists when it is one entry here. Nothing else declares a form. Each slot has a
//! `null_form` and one standard form. The first value of each control is the one that makes no
//! model call and needs no login.

use serde_json::{Value, json};

use crate::contract;
use crate::model::{CLAUDE, CODEX, NO_AGENT};
use crate::telemetry::measurements;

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
    /// `learned` or `mechanical`.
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
                &[Param {
                    name: "max_body_chars",
                    description: "The most characters of one request or reply body that are kept.",
                    example: 20000,
                }],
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
                &[Param {
                    name: "max_evidence_chars",
                    description: "The most characters read from one saved evidence file.",
                    example: 20000,
                }],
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
                &[
                    Param {
                        name: "max_record_chars",
                        description: "The most characters of one record the model reads.",
                        example: 3000,
                    },
                    Param {
                        name: "max_batch_chars",
                        description: "The most characters of records in one call; the rest are listed.",
                        example: 60000,
                    },
                ],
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
                &[Param {
                    name: "max_statement_chars",
                    description: "The most characters of one statement the model reads.",
                    example: 400,
                }],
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
                &[Param {
                    name: "max_part_chars",
                    description: "The most characters of one part the model reads.",
                    example: 2000,
                }],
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
                &[Param {
                    name: "max_label_chars",
                    description: "The most characters of one item's line the model reads.",
                    example: 300,
                }],
                true,
            ),
        ],
    },
    SlotSpec {
        name: "context_select",
        kind: "learned",
        description: "The items that govern the work, inside a budget.",
        forms: &[
            null("Every candidate, with no budget."),
            standard(
                "model",
                "One model call labels the candidates; code cuts them to the token budget and lists every cut.",
                &[
                    Param {
                        name: "token_budget",
                        description: "The most estimated tokens of items in one brief.",
                        example: 6000,
                    },
                    Param {
                        name: "max_item_chars",
                        description: "The most characters of one candidate the model reads.",
                        example: 2000,
                    },
                ],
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
                "The work order, the known statements, records as files, what is not known, and the report format.",
                &[Param {
                    name: "max_inline_chars",
                    description: "The most characters of a record shown inline in the brief.",
                    example: 300,
                }],
                false,
            ),
        ],
    },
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
                CODEX,
                "codex-cli in its non-interactive mode, in the work order's directory.",
            ),
            (
                CLAUDE,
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
        Some(CODEX)
    } else if model_id.starts_with("claude-") {
        Some(CLAUDE)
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
    })
}
