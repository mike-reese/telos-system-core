# telos-system-core

`telos-system-core` is a single-binary Rust agent runtime. It takes one declarative prompt over HTTP and drives an agent tool toward that goal with no human in the loop. Each time new information arrives, the runtime updates a versioned Dolt store of knowledge and truth statements, decides the next work order, assembles a brief, and delegates execution to `codex-cli` or `claude-code`. Every event and measurement goes to stdout as contract-validated JSON lines.

See [DESIGN.md](DESIGN.md) for the full design specification and store rules.

## Architecture

The crate is one Rust package (edition 2024, MSRV 1.88) spanning 30 source files and 9,209 lines under `src/` (`find src -name '*.rs' -print0 | xargs -0 wc -l`). It splits execution into an outer loop and an inner loop.

- **Outer loop** (`src/outer.rs`, `src/steps/`). Runs 12 ordered steps per pass across `ingest`, `interpret`, `retain`, `truth_evidence`, `truth_judgment`, `truth_commit`, `decide`, `confidence_gate`, `context_retrieve`, `context_select`, `context_assemble`, and `capture`. Six steps are mechanical Rust code, and six are model calls validated against strict schemas.
- **Inner loop** (`src/agent.rs`, `src/tools/`). Runs the configured agent tool (`codex-cli`, `claude-code`, or `none`) in the workspace with the assembled brief on stdin, copies the agent session file into `briefs/<work-order>/`, and records every action, message, and reasoning block.
- **Dolt store** (`src/store.rs`). Runs a managed `dolt sql-server` under `<data-dir>/store/` with one database (`knowledge`) and eight tables (`information`, `components`, `statements`, `revisions`, `rejections`, `work_orders`, `session_events`, and `tool_calls`). Every write creates a Dolt commit.
- **Recording proxy and browser capture** (`src/capture.rs`, `src/browser.rs`, `src/knowledge.rs`). Optionally routes environment traffic through a local HTTP capture proxy, exposes store MCP tools (`read`, `discover`, `add_knowledge`) over a Unix socket relay, and manages headless Chromium over the Chrome DevTools Protocol to stream JPEG frames and page events while relaying `@playwright/mcp`.
- **Contract-validated telemetry and views** (`src/contract.rs`, `src/events.rs`, `src/telemetry.rs`, `src/inspect.rs`, `src/views.rs`). Validates every stdout JSON line against the embedded JSON Schemas before emitting it. `telemetry.schema.json` locks the event and measurement vocabulary. Four self-contained HTML views (`loop`, `knowledge`, `browser`, and `passes`) render recorded runs from stdout lines.

## Slots and forms

Each of the 14 configurable slots has a `null_form` and one standard form. With every slot set to `null_form`, the runtime sends the prompt verbatim to the agent once and stops.

| Slot | Kind | `null_form` | Standard form |
| --- | --- | --- | --- |
| `capture` | Mechanical | Gives the agent the direct environment URL. | `proxy` places a recording HTTP proxy in front of the environment and records each full exchange. |
| `ingest` | Mechanical | Wraps each input as one raw record with no source. | `envelope` tags records with principal and channel, splits agent reports, and reads evidence files. |
| `interpret` | Learned | Turns each record into one `unknown` part. | `model` splits records into typed parts (`observation`, `assertion`, `request`, `constraint`, `capability`, `artifact`). |
| `retain` | Mechanical | Keeps nothing across passes. | `dolt` appends records and parts to Knowledge with one Dolt commit per pass. |
| `truth_evidence` | Learned | Passes every current statement. | `model` selects the statements each new part bears on. |
| `truth_judgment` | Learned | Accepts each new part as a statement. | `model` proposes add, supersede, dispute, or retire operations with support references. |
| `truth_commit` | Mechanical | Applies every operation whose target exists. | `validated` checks support existence, version match, and authority rules before committing. |
| `decide` | Learned | Sends the prompt as one work order, then finishes. | `model` chooses `done`, `blocked`, or one work order with action class and confidence. |
| `confidence_gate` | Mechanical | Passes the decision unchanged. | `threshold` requires an accepted statement for `done`, downgrades low-confidence irreversible orders to investigations, and bounds refusals via `max_refusals`. |
| `context_retrieve` | Learned | Returns every current statement. | `model` retrieves statements and Knowledge records relevant to the work order. |
| `context_select` | Learned | Keeps every candidate. | `model` marks candidates as governing or supporting and logs excluded items. |
| `context_assemble` | Mechanical | Writes only the goal and environment URL. | `structured` builds the brief with goal, done condition, constraints, Truth, inline records, files, and report format. |
| `agent_tools` | Agent | Exposes no runtime tools to the agent. | `knowledge` serves `read`, `discover`, and `add_knowledge` over an MCP stdio relay. |
| `agent_browser` | Agent | Starts no browser and exposes no browser tool. | `chromium` launches headless Chromium (1280x800), streams screencast frames and page events, and relays Playwright MCP calls. |

Only `confidence_gate` with form `threshold` accepts a parameter (`max_refusals`). Controls select `agent_harness` (`none`, `codex-cli`, or `claude-code`), `model_id`, `reasoning_effort` (`low`, `medium`, or `high`), `limits.confidence_threshold`, and `limits.time_limit_s`.

## Quickstart

Install Rust 1.88 or newer and [Dolt](https://github.com/dolthub/dolt) (`v2.3.5` is tested in CI and the container image).

1. Build the binary.

```sh
cargo build --locked
```

2. Inspect the emitted system catalog.

```sh
cargo run --locked -- catalog
```

3. Run the offline test suite (72 tests across 13 integration test files in `tests/`, excluding the 2 tests that invoke an installed `codex` binary and the 7 ignored live and browser tests).

```sh
cargo test --locked -- --skip codex_takes_the_
```

4. If `codex` is on your `PATH`, run all 74 non-ignored tests.

```sh
cargo test --locked
```

5. Check formatting and lints.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

To run the ignored browser test (`chromium` and `playwright-mcp` required on `PATH`) or live model tests (logged-in `codex-cli` and `claude-code` required), pass `-- --ignored`.

```sh
cargo test --test browser -- --ignored
cargo test --test live -- --ignored
```

## Contract schemas

`build.rs` embeds all 11 JSON Schema 2020-12 files from the directory named by `CONTRACT_SCHEMAS`. These schemas are vendored in [`schemas/`](schemas/) from [mike-reese/telos-contracts](https://github.com/mike-reese/telos-contracts) at tag `v0.18.0`. `.cargo/config.toml` points `CONTRACT_SCHEMAS` to `schemas` using `relative = true`, so local and CI builds work without external checkouts. Set `CONTRACT_SCHEMAS` in your environment to override the vendored directory. See [schemas/README.md](schemas/README.md) for refresh steps.

## Commands

`telos-system-core` provides five subcommands.

```sh
telos-system-core catalog
telos-system-core view <loop|knowledge|browser|passes>
telos-system-core tools --socket <path>
telos-system-core serve --config <file> --workspace-dir <dir> --data-dir <dir> --environment-url <url>
telos-system-core inspect <records-file> [--pass <n> --step <name>] [--reads] [--json]
```

- `catalog` prints the contract-validated system catalog JSON.
- `view <name>` prints one self-contained HTML document for the named view.
- `tools --socket <path>` runs the stdio MCP relay used by `agent_tools` and `agent_browser`.
- `serve` binds `127.0.0.1:8090` by default, accepts `POST /interface/submissions` with `{contract_version, task}`, replies `201` with a receipt, runs queued prompts sequentially, and writes JSON line records to stdout.
- `inspect` summarizes pass costs, station reads, scrap counts, and classified agent reads from a `records.jsonl` file.

To regenerate `telemetry.schema.json` after changing `src/events.rs`, run `TELEMETRY_SCHEMA_WRITE=1 cargo test --test vocabulary`. To inspect per-function cyclomatic complexity, run `scripts/complexity.sh` (requires `rust-code-analysis-cli` and `jq`).

## Container runtime

`Dockerfile` builds a release binary against the `contracts` build context and packages it on `node:22-bookworm-slim` alongside Dolt `v2.3.5`, `@anthropic-ai/claude-code`, Playwright with Chromium, `@playwright/mcp`, and a host-supplied `codex` context. `docker/start.sh` writes `SYSTEM_CONFIG` to `/etc/system/config.json`, fixes ownership on `/home/agent/.codex` and `/home/agent/.claude`, clears the environment with `env -i`, and starts `telos-system-core serve` as the `agent` user with `--agent-sandbox container`.

## License

MIT. See [LICENSE](LICENSE).
