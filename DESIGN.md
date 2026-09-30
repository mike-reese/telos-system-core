# Design

telos-system-core takes one declarative prompt and works toward it with no person in the loop. The
environment it works in reveals information over time. Each time new information arrives,
telos-system-core revises what it holds true, decides the next work, and gives that work, with the
context it needs, to an agent. The agent acts. What the agent reports, and what it was
observed to do, comes back as new information. It is one Rust binary: each step is a trait,
each form an implementation of it, and the composition root builds one form per step from the
configuration.

## One system, two loops

telos-system-core is one system with two loops. The **outer loop** turns information into Truth
and Truth into the next work order. The **inner loop** is a component the system runs: an agent
tool (codex-cli or claude-code) in a real workspace, with a shell, a browser, and the network.
The system starts the agent with the brief, and the agent acts on the environment itself, as it
chooses. The agent is not a separate party: what it does is the system's own work, recorded
like every step. Only the agent acts on the environment; the outer loop never does.

```
prompt │ work result │ captured exchanges
  → capture            the agent reaches the environment through a recording proxy
  → ingest             each input becomes an information record with its source
  → interpret          records become typed parts
  → retain             records and parts are appended to Knowledge
  → truth_evidence     which statements the new parts bear on
  → truth_judgment     a proposed change to the Truth
  → truth_commit       the change is checked and written as one revision
  → decide             done │ one work order │ blocked, with a confidence
  → confidence_gate    the decision is checked against the Truth and the threshold
  → context_retrieve   candidate items for the work order
  → context_select     the items that govern the work
  → context_assemble   the brief the agent reads
  → agent              the inner loop: the agent tool does the work order; its result goes back to ingest
```

## Steps, forms, and the configuration

Each step is a slot. Each slot has a `null_form` and a standard form. The configuration picks
one form for each slot. Only the composition root reads the configuration.

With every slot at `null_form`, telos-system-core adds nothing: the prompt goes to the agent
verbatim, the agent works once, and the loop ends. That is the plain agent, the floor that
every other form is compared with.

Each step is one of two kinds.

- **Learned (G).** Open-ended judgment: interpret, truth_evidence, truth_judgment, decide,
  context_retrieve, context_select. The standard form is one prompted model call through the
  configured agent tool, with no tools. A mechanical check validates every reply. An invalid
  reply is asked again once, then the loop fails.
- **Mechanical (M).** Rules that must not depend on a model: capture, ingest, retain,
  truth_commit, confidence_gate, context_assemble. The standard form is code.

| Slot | Kind | `null_form` | Standard form |
| --- | --- | --- | --- |
| `capture` | M | The agent gets the environment's address. Nothing is captured. | `proxy`: a recording proxy in front of the environment. Each exchange, with its request and reply bodies whole, becomes a record whose source is the environment. |
| `ingest` | M | Each input becomes one record, raw, with no source. | `envelope`: the prompt, the agent's summary and assertions, each reported observation, each capability, and each captured exchange become separate records with a principal and a channel. |
| `interpret` | G | Each record becomes one part of kind `unknown`. | `model`: every record of the pass goes whole into one call and becomes atomic parts: observation, assertion, request, constraint, capability, artifact. |
| `retain` | M | Nothing is kept in Knowledge; records and parts live for one pass. | `dolt`: records and parts are appended to Knowledge with lineage. One commit per pass. |
| `truth_evidence` | G | Every current statement. | `model`: the statements each new part bears on. Requests are always included. |
| `truth_judgment` | G | Each new part becomes one accepted statement, with no judgment. | `model`: add, supersede, dispute, or retire statements, each with its support. |
| `truth_commit` | M | Every structurally valid operation is applied. | `validated`: support must exist, targets must be current at the expected version, and the authority rule holds. |
| `decide` | G | The first work order is the prompt itself; after one work result, done. | `model`: route and one work order with its reason, done condition, action class, and confidence. |
| `confidence_gate` | M | The decision passes as is. | `threshold`: "done" needs an accepted statement; an irreversible order below the threshold becomes an investigation. |
| `context_retrieve` | G | Every current statement. | `model`: statements and Knowledge records that might govern the work. Requests, constraints, and capabilities are always included. |
| `context_select` | G | Every candidate. | `model`: the items the model labels governing or supporting; every candidate it leaves out is listed as excluded. |
| `context_assemble` | M | The goal only, and the environment's address. | `structured`: goal, done condition, constraints, Truth, records inline and as files, capabilities, and the report format. |

The agent is a control, `agent_harness`: `none` (no agent runs; the brief is kept in the work
order's brief directory), `codex-cli`, or `claude-code`. The model calls of the learned steps
use the same tool and model. Each tool is one adapter in `src/tools/`, chosen by that control:
its command lines (`codex exec --json`; `claude --print --output-format stream-json`), the
actions and last message in its stream, and its session file, where its token counts are. The agent works in the one workspace, the same for every work
order; it gets the brief on stdin.

One form has a param: `threshold`'s `max_refusals`, the refusals of "done" in a row before the
loop stops as blocked. The confidence threshold is `limits.confidence_threshold`, and the time
limit is `limits.time_limit_s`. Each model call reads its records, statements, parts, and
candidates whole, and the brief holds each item whole.

## What is kept, and where

The system's state lives in its data directory (`--data-dir`, `/var/lib/system` in the image):
its memory. Dolt is the store, under `store/`: one database, `knowledge`, served by
`dolt sql-server` for the process. Every write is a Dolt commit, so every Truth revision can be
read back. Each work order's brief, `BRIEF.md`, its files, and the copy of the agent's session
file, `session.jsonl`, are under `briefs/<work order>/`.

| Table | Holds |
| --- | --- |
| `information` | Each record: its source (principal, channel), the work order it came from, its content and hash. Append-only. |
| `components` | Each part a record was interpreted into, with its record. Append-only. |
| `statements` | The Truth. One row per version of a statement. `current` marks the current version. Nothing is deleted. |
| `revisions` | One row per Truth revision: operations applied, rejected, and downgraded. |
| `rejections` | Each rejected operation and why. |
| `work_orders` | Each work order: its goal, reason, done condition, action class, confidence, constraints, brief directory, brief, and the brief's size. A work order is data. |
| `session_events` | Every raw event line of every agent session, in order. |

The data directory is the system's own. Whoever runs the process decides what to keep of it.

## The rules the mechanical steps keep

1. **A source is fixed by the runtime, never by a model.** The prompt's principal is `owner`.
   What the agent writes is `agent`. What the proxy records is `environment`.
2. **An assertion is not an observation.** The agent's summary, conclusions, and "done" are
   assertions. A statement is `accepted` only when its support holds an observation, a record
   from the environment, or a record from the owner. Otherwise it is downgraded to `asserted`.
3. **Truth changes by revision, never by recomputation.** Each pass proposes a delta. The
   commit checks it and writes one revision. A superseded or retired statement keeps its rows.
4. **"Done" needs evidence.** The gate refuses "done" unless the decision cites an accepted
   statement. After a set number of refusals in a row, the loop stops as blocked.
5. **No guessing through an irreversible action.** An order whose action class is
   `irreversible` and whose confidence is below the configured threshold becomes an
   investigation that must not take the action.
6. **Nothing leaves a brief silently.** Every candidate the selection does not put into the
   brief is listed in the step's record as excluded.

## Telemetry

The records go to stdout, one JSON line each, and nothing else does: logs go to stderr, and
every process the system starts gets its own stdout (`process::command`; `clippy.toml` refuses a
print or a bare `Command::new`). The process does not know where its stdout goes. The
vocabulary is types, in `events.rs`: the events and their payloads (`Event`), and the
measurements (`Measure`), from which the catalog is made. `telemetry.schema.json` is the whole
vocabulary as one document, and a test fails when it and the code differ, so a new name is a
change to that file. Before each terminal the recorder writes the four core measurements:
`total_tokens`, `input_tokens`, `output_tokens`, and `elapsed_s`.

Every step writes one `step` record: the pass, the form, the duration, the model calls with
their exact prompts, replies, and token counts, what the step read (ids and counts), and what
it produced. The agent's session is recorded three times: raw, line by line, in `session_events`;
as one `agent_action` record per tool call, with the command, file, or address it used and the
whole output of a command; and as the tool's own session file, copied beside the brief as
`session.jsonl` when the tool ends, for any reason. The agent's token counts come from that
file, so a session the time limit ended still reports what it spent. Each captured exchange is
one `exchange` record. Measurements carry the running totals:
tokens by step and in total, seconds by step, passes, work orders, Truth size, rejections,
gate interventions, and the size of each brief.

`telos-system-core inspect <records file>` reads a file of those lines back. It shows, for each
pass, what each step read and produced and what it cost, and for each work order what the brief
offered and what the agent actually read: brief files, workspace files, the environment, the
web, and other files. Classification happens when the report is made, under the rule
`read-class:2`; nothing classified is stored.

The same report treats each pass as one line of thirteen stations, the twelve steps and the
agent, and shows one row per station in loop order: the form that ran, its seconds and tokens,
what it read and what it made as one count each, what it discarded (candidates the selection
excluded, operations rejected or downgraded, decisions the gate changed, model replies that
failed the check), and, where the records show it, how much of its output the next
station took: the brief files the agent opened, the retrieved items selected, the statements
the work order cites, the operations the commit applied. Below each pass it names the station
with the most seconds, the one with the most tokens, and the one with the most scrap for what
it read. Every count comes from the step's own record; the report maps each form's keys and
adds nothing to the records.

## Limits of this version

- The agent can bypass the proxy if it finds the environment's own address.
- A private profile of the owner is not read yet.
- Knowledge starts empty for each process. Snapshots are not built. The store creates its
  tables at start, so a later process cannot reopen an earlier data directory yet.
- The learned steps are prompted frontier-model calls. None is trained.
