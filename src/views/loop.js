// The loop: one pass as a ring of the twelve steps, then the agent. A station is lit from its
// start record to its end record: `step_started` to `step`, or `agent_started` to
// `agent_ended`. Each station shows its last seconds and tokens. A click opens the station's
// last record: a step's whole `step` record, or the agent's session, its actions and its tool
// calls in order.
(function () {
  "use strict";
  var STEPS = ["capture", "ingest", "interpret", "retain", "truth_evidence", "truth_judgment",
    "truth_commit", "decide", "confidence_gate", "context_retrieve", "context_select",
    "context_assemble"];
  var STATIONS = STEPS.concat(["agent"]);
  var SVG = "http://www.w3.org/2000/svg";
  var RADIUS = 140;
  var state = fresh();
  var chosen = null;
  var shown = null;

  function fresh() {
    return { prompt: null, task: "", pass: null, order: null, lit: null, last: {},
      sessions: {}, agentOrder: null, ended: null, changed: 0 };
  }

  function session(order) {
    if (!state.sessions[order]) state.sessions[order] = [];
    return state.sessions[order];
  }

  View.on("reset", function () {
    state = fresh();
  });

  View.on("record", function (record, when) {
    var p = record.payload || {};
    state.changed += 1;
    switch (record.event) {
      case "prompt_started":
        state.prompt = p.prompt_id;
        state.task = p.task || "";
        state.pass = null;
        state.order = null;
        state.lit = null;
        state.ended = null;
        break;
      case "step_started":
        state.pass = p.pass;
        state.order = p.work_order_id || null;
        state.lit = { station: p.step, since: when };
        break;
      case "step":
        state.last[p.step] = { record: p, seconds: (p.duration_ms || 0) / 1000,
          tokens: (p.usage || {}).total_tokens || 0 };
        if (state.lit && state.lit.station === p.step) state.lit = null;
        break;
      case "agent_started":
        state.pass = p.pass;
        state.order = p.work_order_id;
        state.agentOrder = p.work_order_id;
        state.lit = { station: "agent", since: when };
        session(p.work_order_id);
        break;
      case "agent_action":
        session(p.work_order_id).push({ kind: "action", seq: record.seq, time: record.time, payload: p });
        break;
      case "agent_ended":
        state.last.agent = { record: p, seconds: (p.duration_ms || 0) / 1000,
          tokens: (p.usage || {}).total_tokens || 0 };
        if (state.lit && state.lit.station === "agent") state.lit = null;
        break;
      case "store_write":
        if (p.table === "tool_calls") {
          (p.rows || []).forEach(function (row) {
            session(row.work_order_id).push({ kind: "tool_call", seq: record.seq, time: record.time, payload: row });
          });
        }
        break;
      case "prompt_ended":
        state.lit = null;
        state.ended = p.status;
        break;
      case "terminal":
        state.lit = null;
        break;
    }
  });

  function svg(tag, attributes, text) {
    var element = document.createElementNS(SVG, tag);
    Object.keys(attributes).forEach(function (name) { element.setAttribute(name, attributes[name]); });
    if (text !== undefined) element.textContent = text;
    return element;
  }

  function place(index) {
    var angle = -Math.PI / 2 + index * 2 * Math.PI / STATIONS.length;
    return { x: Math.cos(angle) * RADIUS, y: Math.sin(angle) * RADIUS, angle: angle };
  }

  function drawRing() {
    var ring = document.getElementById("ring");
    ring.textContent = "";
    ring.appendChild(svg("circle", { class: "track", cx: 0, cy: 0, r: RADIUS }));
    STATIONS.forEach(function (name, index) {
      var at = place(index);
      var last = state.last[name];
      var classes = ["station"];
      if (last) classes.push("ran");
      if (state.lit && state.lit.station === name) classes.push("lit");
      if (chosen === name) classes.push("chosen");
      var group = svg("g", { class: classes.join(" "), "data-station": name });
      group.appendChild(svg("circle", { cx: at.x, cy: at.y, r: 15 }));
      group.appendChild(svg("text", { class: "number", x: at.x, y: at.y }, String(index + 1)));
      var right = Math.cos(at.angle) >= -0.01;
      var lx = at.x + Math.cos(at.angle) * 24;
      var ly = at.y + Math.sin(at.angle) * 24;
      var anchor = Math.abs(Math.cos(at.angle)) < 0.2 ? "middle" : (right ? "start" : "end");
      var dy = Math.sin(at.angle) < -0.9 ? -10 : 0;
      group.appendChild(svg("text", { class: "name", x: lx, y: ly + dy, "text-anchor": anchor }, name));
      var cost = last ? View.seconds(last.seconds) + " · " + View.number(last.tokens) + " tok" : "–";
      group.appendChild(svg("text", { class: "cost", x: lx, y: ly + dy + 12, "text-anchor": anchor }, cost));
      group.addEventListener("click", function () {
        chosen = name;
        shown = null;
        draw();
      });
      ring.appendChild(group);
    });
    var centre = svg("g", { class: "centre" });
    var task = state.task.length > 60 ? state.task.slice(0, 57) + "…" : state.task;
    centre.appendChild(svg("text", { class: "line", x: 0, y: -46 }, state.prompt || "no prompt yet"));
    centre.appendChild(svg("text", { class: "line", x: 0, y: -30 }, task));
    centre.appendChild(svg("text", { class: "big", x: 0, y: -4 },
      state.pass === null ? "–" : "pass " + state.pass));
    centre.appendChild(svg("text", { class: "line", x: 0, y: 14 }, state.order || "no work order"));
    centre.appendChild(svg("text", { class: "now", id: "now", x: 0, y: 38 }, now()));
    ring.appendChild(centre);
  }

  // The running station and the time since it was lit, on the view's clock.
  function now() {
    if (state.lit) {
      var clock = View.clock();
      var since = clock === null || isNaN(state.lit.since) ? 0 : (clock - state.lit.since) / 1000;
      return state.lit.station + " · " + View.seconds(Math.max(0, since));
    }
    return state.ended ? "ended: " + state.ended : "between stations";
  }

  function stepDetail(name) {
    var last = state.last[name];
    if (!last) return [View.h("p", { class: "empty", text: name + " has not run yet." })];
    var r = last.record;
    var parts = [View.h("h2", {}, [name + " ", View.h("small", { text: r.form + " · pass " + r.pass +
      " · " + View.seconds(last.seconds) + " · " + View.number(last.tokens) + " tokens" +
      (r.work_order_id ? " · " + r.work_order_id : "") })])];
    if (r.error) parts.push(View.h("p", { class: "bad", text: "error: " + r.error }));
    parts.push(View.block("Read", r.read));
    parts.push(View.block("Produced", r.produced));
    (r.calls || []).forEach(function (call, index) {
      var details = View.h("details", { open: "", "data-key": name + "-call-" + index }, [
        View.h("summary", { text: "Model call " + (index + 1) + " · " +
          View.seconds((call.duration_ms || 0) / 1000) + " · " +
          View.number((call.usage || {}).total_tokens) + " tokens" + (call.error ? " · " + call.error : "") }),
        View.block("Prompt", call.prompt),
        View.block("Reply", call.reply),
      ]);
      parts.push(details);
    });
    parts.push(View.h("details", { "data-key": name + "-record" }, [
      View.h("summary", { text: "The whole record" }), View.h("pre", { text: View.json(r) })]));
    return parts;
  }

  function agentDetail() {
    var order = state.agentOrder;
    if (!order) return [View.h("p", { class: "empty", text: "The agent has not started." })];
    var last = state.last.agent;
    var ended = last && last.record.work_order_id === order ? last.record : null;
    var summary = order + (ended ? " · " + ended.agent + " · " + ended.stop_reason + " · " +
      View.seconds(last.seconds) + " · " + View.number(last.tokens) + " tokens" +
      (ended.session_id ? " · session " + ended.session_id : "") : " · working");
    var parts = [View.h("h2", {}, ["agent ", View.h("small", { text: summary })])];
    var items = session(order);
    if (!items.length) parts.push(View.h("p", { class: "empty", text: "No action and no tool call yet." }));
    var list = View.h("ol", { class: "items" });
    items.forEach(function (item, index) {
      var p = item.payload;
      var head = item.kind === "action"
        ? [View.h("span", { class: "tool", text: p.tool }), " " + (p.reference || "")]
        : [View.h("span", { class: "tool", text: "tool " + p.tool }), " " + p.tool_call_id +
          (p.error ? " · error: " + p.error : "")];
      list.appendChild(View.h("li", {}, [View.h("details", { "data-key": order + "-" + index }, [
        View.h("summary", {}, head), View.h("pre", { text: View.json(p) })])]));
    });
    parts.push(list);
    if (ended) {
      parts.push(View.h("details", { "data-key": order + "-ended" }, [
        View.h("summary", { text: "The agent_ended record" }), View.h("pre", { text: View.json(ended) })]));
    }
    return parts;
  }

  function drawDetail() {
    if (!chosen) return;
    var key = chosen + ":" + state.changed;
    if (shown === key) return;
    shown = key;
    var section = document.getElementById("detail");
    var open = {};
    section.querySelectorAll("details[open][data-key]").forEach(function (d) { open[d.getAttribute("data-key")] = true; });
    var parts = chosen === "agent" ? agentDetail() : stepDetail(chosen);
    section.textContent = "";
    parts.forEach(function (part) { section.appendChild(part); });
    section.querySelectorAll("details[data-key]").forEach(function (d) {
      if (open[d.getAttribute("data-key")]) d.open = true;
    });
  }

  function draw() {
    drawRing();
    drawDetail();
  }

  View.on("drawn", draw);
  setInterval(function () {
    var text = document.getElementById("now");
    if (text) text.textContent = now();
  }, 250);
  draw();
})();
