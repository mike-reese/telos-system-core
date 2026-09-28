# telos-system-core

telos-system-core takes one declarative prompt and works toward it with no person in the loop.
Each time new information arrives, it revises what it holds true, decides the next work, and
gives that work, with the context it needs, to an agent tool. The agent acts on the environment.
What the agent reports, and what it was observed to do, comes back as new information. It is
one Rust binary. The design, its rules, and its store are in [DESIGN.md](DESIGN.md).

## What the process does

The process serves one front on `127.0.0.1:8090`. `POST /interface/submissions` with
`{contract_version, task, key}` replies 201 with a receipt and queues the prompt. One worker
runs the prompts in order. For each prompt the outer loop runs passes of twelve steps until it
decides done, stops as blocked, reaches the time limit, or fails. Each work order gets its own
directory in the workspace: `0001`, `0002`, ... The agent tool works there.

Every event goes to `<telemetry dir>/records.jsonl`, and every line is checked against the
contract's schemas before it is written: `ready` first, then one `step` record per step call,
one `agent_action` record per tool call of the agent, one `exchange` record per captured
request, the measurements, and one `terminal` when a prompt's loop ends. The store is one Dolt
database served by `dolt sql-server`. When a prompt ends, the database is copied to
`<telemetry dir>/knowledge/`, with its whole history.

## Slots and forms

Each slot has a `null_form` and one standard form. With every slot at `null_form`, the agent
reads the prompt and nothing else, works once, and the loop ends.

| Slot | `null_form` | Standard form and params |
| --- | --- | --- |
| `capture` | The agent gets the environment's own address; nothing is recorded. | `proxy`: a recording proxy in front of the environment. `max_body_chars`. |
| `ingest` | Each input is one raw record with no source. | `envelope`: records with a principal and a channel; the agent's report split into parts. `max_evidence_chars`. |
| `interpret` | Each record is one part of kind `unknown`. | `model`: one model call splits records into typed parts. `max_record_chars`, `max_batch_chars`. |
| `retain` | Nothing is kept in Knowledge. | `dolt`: records and parts appended to Knowledge, one commit per pass. |
| `truth_evidence` | Every current statement. | `model`: the statements each new part bears on. `max_statement_chars`. |
| `truth_judgment` | Each new part becomes an accepted statement. | `model`: add, supersede, dispute, or retire, with support. `max_part_chars`. |
| `truth_commit` | Every operation whose target exists is applied. | `validated`: support, version, and authority rules. |
| `decide` | The prompt is the first work order; after one result, done. | `model`: route, work order, action class, confidence. |
| `confidence_gate` | The decision passes as is. | `threshold`: done needs an accepted statement; irreversible work below the threshold is held. `max_refusals`. |
| `context_retrieve` | Every current statement. | `model`: statements and Knowledge records that might govern the work. `max_label_chars`. |
| `context_select` | Every candidate, no budget. | `model`: governing and supporting items, cut to a budget. `token_budget`, `max_item_chars`. |
| `context_assemble` | The goal and the environment's address. | `structured`: the work order, the Truth, records as files, the report format. `max_inline_chars`. |

The controls: `agent_harness` is `none` (no agent runs; the brief is written into the work
order's directory), `codex-cli`, or `claude-code`. `model_id` names a model that tool reaches:
`gpt-6-*` through codex-cli, `claude-*` through claude-code. `reasoning_effort` is `medium`,
`low`, or `high`. The model forms use the same tool and model as the agent; with `none`, no
model form can be chosen. `limits.confidence_threshold` is the gate's threshold, and
`limits.time_limit_s` bounds each prompt.

The measurements: tokens in total and by kind, tokens of the outer loop, of the agent, and of
each model step, seconds of each step and of the agent, the size of the latest brief, and the
counts of passes, work orders, Knowledge records, Truth statements, captured exchanges, agent
actions, rejected and downgraded operations, gate interventions, and records left out of
interpretation.

## The startup script

`docker/start.sh` runs once. It reads `ARM_KEY`, `SYSTEM_COMMIT`, `SYSTEM_CONFIG`,
`TELEMETRY_DIR`, and `ENVIRONMENT_URL`. It writes `SYSTEM_CONFIG` to
`/etc/system/config.json`, owned by root and read-only, gives any login files in
`/home/agent/.codex` and `/home/agent/.claude` to the user `agent`, and starts, as `agent`:

```
telos-system-core serve --config /etc/system/config.json --telemetry-dir "$TELEMETRY_DIR" \
  --workspace-dir /workspace --environment-url "$ENVIRONMENT_URL" --key "$ARM_KEY" \
  --commit "$SYSTEM_COMMIT" --host 127.0.0.1 --port 8090 --agent-sandbox container
```

The process reads no variable. `catalog` as the container's command prints the catalog. The
image holds the binary, Dolt, codex-cli, claude-code, Playwright with Chromium, curl, git, and
jq. The build compiles the binary against the contract's JSON schemas, from the directory that
`CONTRACT_SCHEMAS` names.

## Commands

```
cargo run -- catalog                            # the system catalog, as JSON
cargo run -- inspect <telemetry dir>            # what each step read, and what the agent read
cargo run -- inspect <dir> --pass 2 --step decide   # one step's exact prompts and replies
cargo run -- inspect <dir> --reads              # every read of every agent action, classified
cargo run -- inspect <dir> --json               # the same report as JSON
cargo test                                      # the tests; they need `dolt` on the path
cargo test --test live -- --ignored             # the live tests: real model calls, logged-in tools
cargo fmt --check && cargo clippy --all-targets -- -D warnings
scripts/complexity.sh                           # cyclomatic complexity of every function
```

`scripts/complexity.sh` needs `rust-code-analysis-cli` (`cargo install rust-code-analysis-cli
--locked`) and `jq`.
