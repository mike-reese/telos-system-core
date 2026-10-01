# telos-system-core

telos-system-core takes one declarative prompt and works toward it with no person in the loop.
Each time new information arrives, it revises what it holds true, decides the next work, and
gives that work, with the context it needs, to an agent tool. The agent acts on the environment.
What the agent reports, and what it was observed to do, comes back as new information. It is
one Rust binary. The design, its rules, and its store are in [DESIGN.md](DESIGN.md).

## What the process does

The process serves one front on `127.0.0.1:8090`. `POST /interface/submissions` with
`{contract_version, task}` replies 201 with a receipt that names the prompt, and queues it. One
worker runs the prompts in order. For each prompt the outer loop runs passes of twelve steps
until it decides done, stops as blocked, reaches the time limit, or fails. A work order is a
row of the store; its brief, the brief's files, and the copy of the agent's session file are
kept in `briefs/<work order>/` of the data directory. The agent tool works in the one
workspace, with the brief on stdin.

Every event goes to stdout, one JSON line each, and every line is checked against the
contract's schemas before it is written: `ready` first, then a `step_started` and a `step`
record per step call, an `agent_started` and an `agent_ended` record per work order, a
`store_read` or `store_write` record for each read and write of the store with the station that
made it,
one `agent_action` record per tool call, message, or reasoning of the agent, one `exchange`
record per captured request, with `agent_browser` at `chromium` one `browser_page` record per
page opened, navigated, or closed and one `browser_frame` record per frame the browser paints,
the measurements, the four core measurements, and one `terminal` when a prompt's loop
ends. Nothing else goes to stdout. The events and measurements are types in `events.rs`, and
`telemetry.schema.json` is their whole vocabulary. The store is one Dolt database served by
`dolt sql-server`, in `store/` of the data directory, with its whole history.

## Slots and forms

Each slot has a `null_form` and one standard form. With every slot at `null_form`, the agent
reads the prompt and nothing else, works once, and the loop ends.

| Slot | `null_form` | Standard form and params |
| --- | --- | --- |
| `capture` | The agent gets the environment's own address; nothing is recorded. | `proxy`: a recording proxy in front of the environment; each exchange is kept whole. |
| `ingest` | Each input is one raw record with no source. | `envelope`: records with a principal and a channel; the agent's report split into parts; evidence files read whole. |
| `interpret` | Each record is one part of kind `unknown`. | `model`: one model call splits every record of the pass into typed parts. |
| `retain` | Nothing is kept in Knowledge. | `dolt`: records and parts appended to Knowledge, one commit per pass. |
| `truth_evidence` | Every current statement. | `model`: the statements each new part bears on. |
| `truth_judgment` | Each new part becomes an accepted statement. | `model`: add, supersede, dispute, or retire, with support. |
| `truth_commit` | Every operation whose target exists is applied. | `validated`: support, version, and authority rules. |
| `decide` | The prompt is the first work order; after one result, done. | `model`: route, work order, action class, confidence. |
| `confidence_gate` | The decision passes as is. | `threshold`: done needs an accepted statement; irreversible work below the threshold is held. `max_refusals`. |
| `context_retrieve` | Every current statement. | `model`: statements and Knowledge records that might govern the work. |
| `context_select` | Every candidate. | `model`: the items the model labels governing or supporting; the rest are listed as excluded. |
| `context_assemble` | The goal and the environment's address. | `structured`: the work order, the Truth, records inline and as files, the report format. |
| `agent_tools` | The agent gets no tools from the system. | `knowledge`: `read`, `discover`, and `add_knowledge` on the store while the agent works. |
| `agent_browser` | No browser starts; the agent gets no browser tool. | `chromium`: one headless Chromium, 1280×800, open from the prompt's start to its end, driven through Playwright's browser tool; every frame it paints is a record. |

Only `confidence_gate`'s `threshold` has a param; every other standard form takes `params: {}`.
Every model call and every brief holds its inputs whole.

The controls: `agent_harness` is `none` (no agent runs; the brief is kept in the work order's
brief directory), `codex-cli`, or `claude-code`. `model_id` names a model that tool reaches:
`gpt-*` through codex-cli, `claude-*` through claude-code. `reasoning_effort` is `medium`,
`low`, or `high`. The model forms use the same tool and model as the agent; with `none`, no
model form can be chosen. `limits.confidence_threshold` is the gate's threshold, and
`limits.time_limit_s` bounds each prompt.

The measurements: tokens in total and by kind, tokens of the outer loop, of the agent, and of
each model step, seconds of each step and of the agent, seconds since the submission
(`elapsed_s`), the size of the latest brief, and the
counts of passes, work orders, Knowledge records, Truth statements, captured exchanges, agent
actions, rejected and downgraded operations, and gate interventions.

## The startup script

`docker/start.sh` runs once. It reads `SYSTEM_CONFIG` and `ENVIRONMENT_URL`. It writes
`SYSTEM_CONFIG` to `/etc/system/config.json`, owned by root and read-only, gives any login
files in `/home/agent/.codex` and `/home/agent/.claude` to the user `agent`, and starts, as
`agent`, with a clear environment (`env -i`, then `HOME`, `PATH`, `LANG`, and the Playwright and
Node paths):

```
telos-system-core serve --config /etc/system/config.json --workspace-dir /workspace \
  --data-dir /var/lib/system --environment-url "$ENVIRONMENT_URL" \
  --host 127.0.0.1 --port 8090 --agent-sandbox container
```

The process reads no variable, and nothing it starts inherits one of the script's. `catalog` as the container's command prints the catalog. The
image holds the binary, Dolt, codex-cli, claude-code, Playwright with Chromium (on the path as
`chromium`), Playwright's browser tool `@playwright/mcp` (the newest at the build, as
`playwright-mcp`), curl, git, and jq. The build compiles the binary against the contract's JSON schemas, from the directory that
`CONTRACT_SCHEMAS` names. codex-cli is copied from the named context `codex`, the install
directory of the codex the harness's host runs, so the image carries the host's version and
pins none.

## Commands

```
cargo run -- catalog                            # the system catalog, as JSON
cargo run -- view loop                          # one view the catalog declares, one HTML document
cargo run -- tools --socket <path>              # a tool server over stdio; the agent tool starts it
cargo run -- inspect <records file>            # each step's reads, the agent's reads, the station report
cargo run -- inspect <file> --pass 2 --step decide  # one step's exact prompts and replies
cargo run -- inspect <file> --reads             # every read of every agent action, classified
cargo run -- inspect <file> --json              # the same report as JSON
cargo test                                      # the tests; they need `dolt` and `codex` on the path
TELEMETRY_SCHEMA_WRITE=1 cargo test --test vocabulary   # rewrite telemetry.schema.json
cargo test --test live -- --ignored             # the live tests: real model calls, logged-in tools
cargo test --test browser -- --ignored          # the browser test: `chromium` and `playwright-mcp` on the path
cargo fmt --check && cargo clippy --all-targets -- -D warnings
scripts/complexity.sh                           # cyclomatic complexity of every function
```

`inspect` reads the records back. For each pass it shows what each step read, produced, and
cost, then the station report: the twelve steps and the agent as thirteen stations, each with
its seconds, tokens, what it read and made, what it discarded, and what the next station took,
and the station with the most of each. For each work order it shows what the brief offered and
what the agent opened. `--json` gives the same report as JSON, with a `stations` array per pass.

`view <name>` prints one of the four views the catalog declares, `loop`, `knowledge`, `browser`,
and `passes`: a page that draws this process's own records, given to it line by line.
`tools --socket <path>` is an MCP server the agent tool starts: `knowledge` when `agent_tools` is
`knowledge`, and `browser` when `agent_browser` is `chromium`. It passes each line to the socket
the process serves while the agent works, and each reply back; for `browser` the process passes
the lines on to its own `playwright-mcp` child. `DESIGN.md` says both in full. `docker/start.sh` passes `view` through as it passes `catalog`.

`scripts/complexity.sh` needs `rust-code-analysis-cli` (`cargo install rust-code-analysis-cli
--locked`) and `jq`.
