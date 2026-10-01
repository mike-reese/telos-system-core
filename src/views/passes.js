// The passes: each loop pass as one column, in order, the running pass live. A column shows
// its stations: what came in, what interpret made, how the Truth changed, what decide chose
// and the gate's verdict, what the context kept, and what the agent did, each with its seconds
// and tokens. Underneath, for the pass a click selects (the newest until a click), its
// sessions: every in-step model call with its prompt, reply, and reasoning; every read of the
// pass; the agent's session in order; and the agent's report and token counts. Every value is
// whole.
(function () {
  "use strict";
  var state = fresh();
  var picked = null;
  var shownKey = null;

  function fresh() {
    return { passes: {}, order: [], orders: {}, prompt: null, lit: null, ended: null,
      changed: 0, drawn: -1 };
  }

  View.on("reset", function () {
    state = fresh();
    shownKey = null;
  });

  function pass(n) {
    if (n === null || n === undefined) return null;
    if (!state.passes[n]) {
      state.passes[n] = { n: n, steps: {}, reads: [], statements: {}, records: {}, order: null,
        brief: null, agentStarted: null, agentEnded: null, session: [], changed: 0 };
      state.order.push(n);
      state.order.sort(function (a, b) { return a - b; });
    }
    return state.passes[n];
  }

  // The pass of a row of `tool_calls`: the pass of its work order.
  function passOfOrder(order) {
    return state.orders[order] === undefined ? null : pass(state.orders[order]);
  }

  View.on("record", function (record, when) {
    var p = record.payload || {};
    var at = null;
    switch (record.event) {
      case "prompt_started":
        state.prompt = p;
        state.ended = null;
        break;
      case "step_started":
        at = pass(p.pass);
        state.lit = { pass: p.pass, station: p.step };
        break;
      case "step":
        at = pass(p.pass);
        at.steps[p.step] = { record: p, seq: record.seq };
        at.reads.push({ seq: record.seq, kind: "step", step: p.step, read: p.read });
        if (state.lit && state.lit.station === p.step) state.lit = null;
        break;
      case "work_order":
        at = pass(p.pass);
        at.order = p;
        state.orders[p.work_order_id] = p.pass;
        break;
      case "brief":
        at = pass(p.pass);
        at.brief = p;
        break;
      case "agent_started":
        at = pass(p.pass);
        at.agentStarted = { record: p, when: when };
        state.lit = { pass: p.pass, station: "agent" };
        break;
      case "agent_action":
        at = pass(p.pass);
        at.session.push({ seq: record.seq, time: record.time, kind: "action", payload: p });
        break;
      case "agent_ended":
        at = pass(p.pass);
        at.agentEnded = p;
        if (state.lit && state.lit.station === "agent") state.lit = null;
        break;
      case "store_read":
        at = pass(p.pass);
        at.reads.push({ seq: record.seq, kind: "store", payload: p });
        break;
      case "store_write":
        at = pass(p.pass);
        (p.rows || []).forEach(function (row) {
          if (p.table === "statements") at.statements[row.statement_id + " v" + row.version] = row;
          if (p.table === "information") at.records[row.record_id] = row;
          if (p.table === "tool_calls") {
            var of = passOfOrder(row.work_order_id) || at;
            of.session.push({ seq: record.seq, time: record.time, kind: "tool_call", payload: row });
            of.changed += 1;
          }
        });
        break;
      case "prompt_ended":
        state.ended = p.status;
        state.lit = null;
        break;
      default:
        return;
    }
    if (at) at.changed += 1;
    state.changed += 1;
  });

  // The seconds and tokens of some steps of a pass.
  function cost(at, steps) {
    var seconds = 0, tokens = 0, ran = false;
    steps.forEach(function (name) {
      var step = at.steps[name];
      if (!step) return;
      ran = true;
      seconds += (step.record.duration_ms || 0) / 1000;
      tokens += (step.record.usage || {}).total_tokens || 0;
    });
    return ran ? View.seconds(seconds) + " · " + View.number(tokens) + " tok" : "–";
  }

  function produced(at, step) {
    return at.steps[step] ? at.steps[step].record.produced || {} : null;
  }

  function counts(object) {
    return Object.keys(object || {}).map(function (key) { return key + " " + object[key]; }).join(", ");
  }

  function line(text, muted) {
    return View.h("div", { class: "line" + (muted ? " muted" : ""), text: text });
  }

  function station(at, name, steps, lines, extraCost) {
    var lit = state.lit && state.lit.pass === at.n &&
      (steps.indexOf(state.lit.station) >= 0 || (name === "agent" && state.lit.station === "agent"));
    return View.h("div", { class: "station" + (lit ? " lit" : "") }, [
      View.h("div", { class: "name" }, [name, View.h("span", { class: "cost", text: extraCost || cost(at, steps) })]),
    ].concat(lines.length ? lines : [line("nothing yet", true)]));
  }

  // What came in: the records ingest made, by principal, and the records the agent added.
  function inLines(at) {
    var made = produced(at, "ingest");
    if (!made) return [];
    var lines = [line((made.record_ids || []).length + " records: " + counts(made.by_principal))];
    var read = at.steps.interpret ? at.steps.interpret.record.read.record_ids || [] : [];
    var own = {};
    (made.record_ids || []).forEach(function (id) { own[id] = true; });
    var added = read.filter(function (id) { return !own[id]; });
    if (added.length) lines.push(line("+ " + added.length + " added by the agent: " + added.join(", ")));
    var captured = produced(at, "capture");
    if (captured && captured.exchanges) lines.push(line(captured.exchanges + " exchanges captured", true));
    return lines;
  }

  function interpretLines(at) {
    var made = produced(at, "interpret");
    if (!made) return [];
    var lines = [line((made.component_ids || []).length + " components")];
    if (made.by_kind) lines.push(line(counts(made.by_kind), true));
    return lines;
  }

  function truthLines(at) {
    var lines = [];
    var judged = produced(at, "truth_judgment");
    if (judged) {
      var ops = counts(judged.by_op);
      lines.push(line("proposed " + judged.operations + (ops ? " (" + ops + ")" : "")));
    }
    var committed = produced(at, "truth_commit");
    if (committed) {
      lines.push(line("applied " + (committed.applied || []).length + " · rejected " +
        (committed.rejected || []).length + " · downgraded " + (committed.downgraded || 0)));
      (committed.applied || []).forEach(function (key) {
        var row = at.statements[key];
        lines.push(line(key + (row ? " " + row.status + ": " + row.text : ""), !row));
      });
      (committed.rejected || []).forEach(function (r) {
        lines.push(line("rejected: " + r.reason, true));
      });
    }
    return lines;
  }

  function decideLines(at) {
    var lines = [];
    var step = at.steps.decide;
    if (step) {
      var d = step.record.produced || {};
      lines.push(line(step.record.form + " → " + d.route + (d.confidence !== null && d.confidence !== undefined ? " · confidence " + d.confidence : "")));
      if (d.goal) lines.push(line("goal: " + d.goal));
      if ((d.reason || []).length) lines.push(line("because " + d.reason.join(", "), true));
      if (d.note) lines.push(line(d.note, true));
    }
    var gate = produced(at, "confidence_gate");
    if (gate) lines.push(line("gate: " + gate.route + (gate.changed ? " (changed: " + gate.rule + ")" : " (passed)")));
    return lines;
  }

  function contextLines(at) {
    var lines = [];
    var offered = produced(at, "context_retrieve");
    if (offered) lines.push(line("offered " + (offered.item_ids || []).length + ": " + (offered.item_ids || []).join(", ")));
    var kept = produced(at, "context_select");
    if (kept) {
      var chosen = (kept.governing || []).concat(kept.supporting || []);
      lines.push(line("kept " + chosen.length + ": " + chosen.join(", ")));
      (kept.excluded || []).forEach(function (e) { lines.push(line("excluded " + e.item_id + ": " + e.reason, true)); });
    }
    var brief = produced(at, "context_assemble");
    if (brief) lines.push(line("brief: " + View.number(brief.tokens) + " tokens, " + (brief.files || []).length + " files", true));
    return lines;
  }

  function agentLines(at) {
    var lines = [];
    if (at.order) lines.push(line(at.order.work_order_id + ": " + (at.order.goal || "")));
    var ended = at.agentEnded;
    var actions = at.session.filter(function (item) { return item.kind === "action"; }).length;
    var calls = at.session.filter(function (item) { return item.kind === "tool_call"; }).length;
    if (at.agentStarted || ended) lines.push(line(actions + " actions · " + calls + " tool calls"));
    if (ended) {
      lines.push(line(ended.agent + " · " + ended.stop_reason, true));
      if (ended.final_message) lines.push(line("report: " + ended.final_message));
    } else if (at.agentStarted) {
      lines.push(line("working", true));
    }
    return lines;
  }

  function agentCost(at) {
    var ended = at.agentEnded;
    if (!ended) return "–";
    return View.seconds((ended.duration_ms || 0) / 1000) + " · " + View.number((ended.usage || {}).total_tokens) + " tok";
  }

  function chosenPass() {
    if (picked !== null && state.passes[picked]) return picked;
    return state.order.length ? state.order[state.order.length - 1] : null;
  }

  function drawColumns() {
    var columns = document.getElementById("columns");
    var scroll = columns.scrollLeft;
    var atEnd = scroll + columns.clientWidth >= columns.scrollWidth - 4;
    columns.textContent = "";
    var chosen = chosenPass();
    state.order.forEach(function (n) {
      var at = state.passes[n];
      var running = state.lit && state.lit.pass === n;
      var column = View.h("div", { class: "column" + (chosen === n ? " chosen" : "") + (running ? " running" : "") }, [
        View.h("div", { class: "head" }, ["pass " + n, View.h("span", { text: running ? "running" : "" })]),
        station(at, "in", ["capture", "ingest"], inLines(at)),
        station(at, "interpret", ["interpret"], interpretLines(at)),
        station(at, "Truth", ["truth_evidence", "truth_judgment", "truth_commit"], truthLines(at)),
        station(at, "decide", ["decide", "confidence_gate"], decideLines(at)),
        station(at, "context", ["context_retrieve", "context_select", "context_assemble"], contextLines(at)),
        station(at, "agent", [], agentLines(at), agentCost(at)),
      ]);
      column.addEventListener("click", function () {
        picked = picked === n ? null : n;
        state.drawn = -1;
        draw();
      });
      columns.appendChild(column);
    });
    columns.scrollLeft = picked === null && atEnd ? columns.scrollWidth : scroll;
    var summary = state.order.length + " passes" + (state.ended ? " · ended " + state.ended : "") +
      (picked !== null ? " · pass " + picked + " chosen" : " · following the newest");
    document.getElementById("summary").textContent = summary;
  }

  function sessionItem(item, key) {
    var p = item.payload;
    var head;
    if (item.kind === "action") {
      head = [View.h("span", { class: "tool", text: p.tool }), " ", View.h("span", { class: "when", text: item.time })];
      return View.h("details", { "data-key": key, open: p.tool === "message" || p.tool === "reasoning" ? "" : null }, [
        View.h("summary", {}, head),
        View.block(p.tool === "reasoning" ? "Reasoning" : p.tool === "message" ? "Message" : "Reference", p.reference),
        p.output !== null && p.output !== undefined ? View.block("Output", p.output) : null,
        p.status || p.exit_code !== null && p.exit_code !== undefined
          ? View.h("p", { class: "when", text: "status " + p.status + (p.exit_code !== null && p.exit_code !== undefined ? " · exit " + p.exit_code : "") }) : null,
      ]);
    }
    head = [View.h("span", { class: "tool", text: "tool call " + p.tool }), " " + p.tool_call_id + " ",
      View.h("span", { class: "when", text: (p.started_at || "") + " · " + ((p.duration_ms || 0) / 1000).toFixed(2) + " s" })];
    if (p.error) head.push(View.h("span", { class: "bad", text: " · error" }));
    return View.h("details", { "data-key": key }, [
      View.h("summary", {}, head),
      View.block("Arguments", p.arguments),
      p.error ? View.block("Error", p.error) : null,
      View.block("Result", p.result === null || p.result === undefined ? "none" : p.result),
    ]);
  }

  function sessionParts(at) {
    var parts = [View.h("h2", {}, ["Pass " + at.n + " ", View.h("small", { text:
      (at.order ? at.order.work_order_id + " · " : "") + (state.prompt ? state.prompt.prompt_id : "") })])];
    parts.push(View.h("h3", { text: "Model calls in the steps" }));
    var calls = 0;
    Object.keys(at.steps).map(function (name) { return at.steps[name]; })
      .sort(function (a, b) { return a.seq - b.seq; })
      .forEach(function (step) {
        (step.record.calls || []).forEach(function (call, index) {
          calls += 1;
          var reasoning = call.reasoning || [];
          parts.push(View.h("details", { class: "call", "data-key": step.record.step + "-" + index }, [
            View.h("summary", { text: step.record.step + " · call " + (index + 1) + " · " +
              View.seconds((call.duration_ms || 0) / 1000) + " · " + View.number((call.usage || {}).total_tokens) +
              " tokens" + (reasoning.length ? " · reasoning" : "") + (call.error ? " · " + call.error : "") }),
            View.block("Prompt", call.prompt),
            View.block("Reply", call.reply),
            View.block("Reasoning", reasoning.length ? reasoning.join("\n\n") : "The tool gave no reasoning text."),
            View.block("Tokens", call.usage),
          ]));
        });
      });
    if (!calls) parts.push(View.h("p", { class: "empty", text: "No step of this pass called a model." }));
    parts.push(View.h("h3", { text: "Reads of the pass" }));
    var reads = View.h("ol", { class: "items" });
    at.reads.sort(function (a, b) { return a.seq - b.seq; }).forEach(function (r, index) {
      var text = r.kind === "step"
        ? [View.h("span", { class: "tool", text: r.step + " read" }), " " + JSON.stringify(r.read)]
        : [View.h("span", { class: "tool", text: r.payload.station + " " + r.payload.table }),
           (r.payload.tool_call_id ? " " + r.payload.tool_call_id : "") + " → " +
           (r.payload.ids.length ? r.payload.ids.join(", ") : "a count")];
      reads.appendChild(View.h("li", { "data-key": "read-" + index }, text));
    });
    if (!at.reads.length) reads.appendChild(View.h("li", { class: "empty", text: "No read yet." }));
    parts.push(reads);
    parts.push(View.h("h3", { text: "The agent's session" }));
    if (at.brief) parts.push(View.h("details", { "data-key": "brief" }, [
      View.h("summary", { text: "The brief · " + View.number(at.brief.tokens) + " tokens" }),
      View.h("pre", { text: at.brief.text })]));
    var list = View.h("ol", { class: "items" });
    at.session.sort(function (a, b) { return a.seq - b.seq; }).forEach(function (item, index) {
      list.appendChild(View.h("li", {}, [sessionItem(item, "session-" + index)]));
    });
    if (!at.session.length) list.appendChild(View.h("li", { class: "empty", text: "No action and no tool call in this pass." }));
    parts.push(list);
    var ended = at.agentEnded;
    if (ended) {
      parts.push(View.h("h3", { text: "The report and the tokens" }));
      parts.push(View.block("Report", ended.final_message || "none"));
      parts.push(View.block("Tokens", ended.usage));
      parts.push(View.h("p", { class: "when", text: ended.agent + " · " + ended.stop_reason + " · " +
        View.seconds((ended.duration_ms || 0) / 1000) + (ended.session_id ? " · session " + ended.session_id : "") }));
    }
    return parts;
  }

  function drawSessions() {
    var n = chosenPass();
    var section = document.getElementById("sessions");
    if (n === null) {
      if (shownKey !== "none") {
        section.textContent = "";
        section.appendChild(View.h("p", { class: "empty", text: "No pass yet." }));
        shownKey = "none";
      }
      return;
    }
    var at = state.passes[n];
    var key = n + ":" + at.changed;
    if (shownKey === key) return;
    shownKey = key;
    var open = {};
    section.querySelectorAll("details[data-key]").forEach(function (d) { open[d.getAttribute("data-key")] = d.open; });
    var scroll = section.scrollTop;
    section.textContent = "";
    sessionParts(at).forEach(function (part) { if (part) section.appendChild(part); });
    section.querySelectorAll("details[data-key]").forEach(function (d) {
      var k = d.getAttribute("data-key");
      if (open[k] !== undefined) d.open = open[k];
    });
    section.scrollTop = scroll;
  }

  function draw() {
    if (state.drawn === state.changed) return;
    state.drawn = state.changed;
    drawColumns();
    drawSessions();
  }

  View.on("drawn", draw);
  draw();
})();
