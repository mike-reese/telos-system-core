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
| `agent_tools` | agent | The agent gets no tools from the system: the plain agent. | `knowledge`: three tools on the store while the agent works: `read`, `discover`, and `add_knowledge`. |
| `agent_browser` | agent | No browser starts, and the agent gets no browser tool. | `chromium`: one Chromium kept open for the agent from the prompt's start to its end, driven through Playwright's browser tool, every frame it paints recorded. |

`agent_tools` and `agent_browser` are not steps and not in `STEPS`: they shape the inner loop.
With every slot at `null_form`, they too give the agent nothing.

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
| `tool_calls` | Each call of a knowledge tool: `tool_call_id` (`T-0001`), its work order, the agent's session id, the tool, its arguments, its whole result or its error, when it started, and how long it took. |

## The knowledge tools

With `agent_tools: knowledge`, the main process listens on a Unix socket in the data directory,
`tools.sock`, while the agent works. The agent tool starts `telos-system-core tools --socket
<path>`, an MCP server over stdio named `knowledge` that passes each JSON-RPC line to the
socket and each reply back; it prints nothing else. The main process answers every call, so
only it prints records. In work mode only, claude-code gets `--mcp-config <file>
--strict-mcp-config`, the file `mcp.json` in the work order's brief directory, and codex-cli
gets `-c mcp_servers.knowledge.command=...` and `-c mcp_servers.knowledge.args=[...]`, because it
runs with `--ignore-user-config`. The brief does not name the tools; the agent finds them in
its tool list.

- `read {id}`: one item (`R-`, `C-`, `S-`, or `W-`), whole, with its links out and in. A
  statement is its current version, or its last one.
- `discover {}`: every item with its id, kind, and text, and every link.
- `add_knowledge {text, label}`: one `information` row with the principal `agent`, the channel
  `tool`, the prompt, the pass, and the work order. It returns the record id. The only check is
  that the row is written.

The links come from the store: a part is `part_of` its record, a statement is `supported_by` its
parts, a work order is `because` of its statements, and a record is `from` its work order. A
call's reads and writes come first, each with the call's id, and its `tool_calls` row last.
Every record the agent added during a work order joins the next pass's records at
`interpret`, after the records `ingest` made. It is interpreted once and stored once: `retain`
stores only the records `ingest` made.

The data directory is the system's own. Whoever runs the process decides what to keep of it.

## The browser

With `agent_browser: chromium`, the main process starts one Chromium when a prompt starts,
before the first work order, and stops it when the prompt ends, before the prompt's last
records. It is the Chromium Playwright installs, on the path as `chromium`. It runs headless at
1280×800, with its remote debugging port on `127.0.0.1` and its profile in a temporary directory
outside the data directory, not kept; it runs with `--no-sandbox`, as Playwright launches it,
since the container is the sandbox. Every work order finds the pages, cookies, and state the last
one left. The agent reaches the environment at the same address the brief gives it.

- **The stream.** The main process attaches to the browser over its debugging protocol, through
  one synchronous websocket (`tungstenite`) read by one thread, and starts a screencast of every
  page: JPEG at quality 60, at most 1280×800. Each `Page.screencastFrame` becomes one
  `browser_frame` record (`page_id`, `data` in base64, the frame's own `metadata`) and is
  acknowledged at once; no frame is dropped, and an idle page sends none. Each page opened,
  navigated to another address, or closed becomes one `browser_page` record (`page_id`,
  `happened`, `url`, and the `title` the browser reports at that moment). A later change of the
  title alone prints no record.
- **The tool.** For each work order the main process serves the tool server `browser` on
  `browser.sock` in the data directory, reached through the same relay, `tools --socket`, as the
  knowledge tools. For each connection it runs the installed `playwright-mcp --cdp-endpoint
  <the browser's address>` as a child over stdio, in the workspace, and passes every line both
  ways. The agent tool's MCP configuration holds both servers when both slots serve one. The
  agent sees Playwright's own tools, with their own names and descriptions; the brief does not
  name them. Each tool call is one row of `tool_calls` with its `store_write` record, of the
  station `agent`, tied to its session and its work order, written when its reply comes back
  and before the reply goes on.
- **What is not seen.** A browser the agent starts in its own script is not the streamed one.
  The agent can find the debugging port and attach its own Playwright to it: that browser is the
  streamed one, so it is seen.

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

Every step writes one `step_started` record when it begins (the pass, the step, the form, the
work order) and one `step` record when it ends: the pass, the form, the duration, the model
calls with their exact prompts, replies, and token counts, what the step read (ids and counts),
and what it produced. The agent's work order begins with one `agent_started` record and ends
with `agent_ended`, which names the tool's own session id: claude's session id, or codex's
thread id.

Every read and write of a row is a record of the station that made it, printed after the
statement succeeds: `store_read` (`table`, and the `ids` of the rows it returned, empty for a
count) and `store_write` (`table`, `operation`, `insert` or `update`, and `rows`, each row
whole: an update's row is read back by its key). Both name `prompt_id`, `pass`,
`work_order_id`, `tool_call_id`, and `station`: one of the twelve steps; `agent` for a tool
call; or `loop` for the loop's own calls outside any step: the work order row, the brief, the
session lines, the two Truth reads between steps, and the knowledge count. Each store method
takes the caller's station, so the worker thread's session lines and the tool thread's calls
never mix. A Dolt commit is not a row and prints nothing; the step record names it. The agent's session is recorded three times: raw, line by line, in `session_events`;
as one `agent_action` record per tool call, with the command, file, or address it used and the
whole output of a command, and per message and per reasoning text the tool gives (codex's
`reasoning` items, and each claude `thinking` block that has text); and as the tool's own session file, copied beside the brief as
`session.jsonl` when the tool ends, for any reason. The agent's token counts come from that
file, so a session the time limit ended still reports what it spent. Each captured exchange is
one `exchange` record. Each in-step model call keeps, on its entry in the step record's `calls`,
the `reasoning` of its own stream: the text of each `reasoning` action, in order, `[]` when the
tool gave none. With `agent_browser: chromium`, each page event is a `browser_page` record and
each frame a `browser_frame` record, above. Measurements carry the running totals:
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

## The views

The catalog declares four views, `loop`, `knowledge`, `browser`, and `passes`. `telos-system-core view <name>` prints
one self-contained HTML document: its scripts and styles inline, nothing loaded. Its sources
are under `src/views/`, joined at compile time; Cytoscape.js is vendored in
`src/views/vendor/`, with its licence. A view's only input is the messages of its parent
window: `{"kind": "reset"}`, and `{"kind": "lines", "lines": [...]}`, each string one stdout
line of the process, in order. Its picture is a function of the lines since the last reset,
and it sends nothing back. Its clock is the `time` of the newest line plus the wall time since
that line arrived. Both work in light and dark.

- `loop` draws one pass as a ring: the twelve steps in order, then the agent. A station is lit
  from its start record to its end record. Each shows its last seconds and tokens; the centre
  shows the prompt, the pass, the work order, and the time since the station was lit. A click
  on a step opens its last `step` record whole; a click on the agent opens the session: its
  `agent_action` records and its tool calls, in order, whole.
- `knowledge` draws the graph of the store. A node is a `store_write` row of `information`,
  `components`, `statements` (the newest version; the earlier ones are its history), or
  `work_orders`. The edges are the links above, and `given` from a work order to each item of
  its brief. The fill counts the reads that chose an item: the statements `truth_evidence`
  produced, the statements `decide` gave as its reason, the items a brief handed the agent,
  and the items the agent read with `read`. Every store read and write flashes a ring on its
  node that fades over 3 s; a read and a write have their own colours. `discover` flashes and
  does not fill. Cytoscape's `cose` lays out the first draw; a later node is placed next to a
  neighbour. A click on a node shows the item whole and every read and write of it, with the
  station, the pass, the tool call, and the time.
- `browser` looks like the browser: a tab strip and an address bar from the `browser_page`
  records, and the newest `browser_frame` of the tab shown, which is the tab with the newest frame
  unless a click picks another. Beside it, the browser tool calls in order, each with its
  arguments, its result, and its time: the rows of `tool_calls` whose tool Playwright names
  `browser_*`.
- `passes` shows each loop pass as one column, in order, the running pass live. Each column
  shows its stations, each with its seconds and tokens: in (the records `ingest` made, by
  principal, with the records the agent added), interpret (the components, by kind), Truth (the
  operations proposed, applied, and rejected, and the statements added or changed), decide (the
  form, the route, the goal, the confidence, the reasons, and the gate's verdict), context
  (what was offered, kept, and excluded, with reasons), and the agent (the work order, its
  seconds, its tokens, its count of actions and tool calls, and its report). Underneath, for the
  pass a click selects (the newest until a click), its sessions: every in-step model call with
  its exact prompt, its reply, and its reasoning; every read of the pass, each step's `read` and
  each `store_read`; the agent's session in order, its messages, reasoning, actions, and tool
  calls, knowledge and browser, each with its arguments and result; and the agent's report and
  token counts. Every value is whole.

## Limits of this version

- The agent can bypass the proxy if it finds the environment's own address.
- The agent runs as the same user as the system, and Dolt listens on localhost with no
  password, so an agent can reach the store around its tools. Such a read prints nothing.
- A private profile of the owner is not read yet.
- Knowledge starts empty for each process. Snapshots are not built. The store creates its
  tables at start, so a later process cannot reopen an earlier data directory yet.
- The learned steps are prompted frontier-model calls. None is trained.
