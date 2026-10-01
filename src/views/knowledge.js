// The knowledge graph: the items of the store and their links, from the system's records.
//
// A node is a row the store wrote: a record, a part, a statement (its newest version; the
// earlier ones are its history), or a work order. The links are the store's own: a part is
// `part_of` its record, a statement is `supported_by` its parts, a work order is `because` of
// its statements, a record is `from` its work order, and a work order was `given` each item of
// its brief. The fill counts the reads that chose an item: the statements `truth_evidence`
// produced, the statements `decide` gave as its reason, the items of a brief, and the items the
// agent read with `read`. Every store read and write flashes a ring on its node, which fades
// over 3 s of the view's clock. A click shows the item whole and every read and write of it.
(function () {
  "use strict";
  var TABLES = {
    information: { key: "record_id", type: "record" },
    components: { key: "component_id", type: "component" },
    statements: { key: "statement_id", type: "statement" },
    work_orders: { key: "work_order_id", type: "work_order" },
  };
  var FADE_MS = 3000;
  var model = fresh();
  var chosen = null;
  var laidOut = false;
  var active = {};

  function fresh() {
    return { nodes: {}, edges: {}, pendingFill: {}, maxFill: 0, changed: 0 };
  }

  function node(id, type) {
    var n = model.nodes[id];
    if (!n) {
      n = { id: id, type: type, row: null, history: [], fill: model.pendingFill[id] || 0,
        accesses: [], read: -Infinity, write: -Infinity, retired: false };
      delete model.pendingFill[id];
      model.nodes[id] = n;
      model.maxFill = Math.max(model.maxFill, n.fill);
    }
    return n;
  }

  function fill(id) {
    if (typeof id !== "string") return;
    var n = model.nodes[id];
    if (!n) {
      model.pendingFill[id] = (model.pendingFill[id] || 0) + 1;
      return;
    }
    n.fill += 1;
    model.maxFill = Math.max(model.maxFill, n.fill);
  }

  function edge(from, link, to) {
    if (typeof from !== "string" || typeof to !== "string" || !from || !to) return;
    var id = from + " " + link + " " + to;
    model.edges[id] = { id: id, from: from, to: to, link: link };
  }

  // The links of one kind out of a node: the ones its newest row names, and no other.
  function links(from, link, targets) {
    Object.keys(model.edges).forEach(function (id) {
      var e = model.edges[id];
      if (e.from === from && e.link === link && targets.indexOf(e.to) < 0) delete model.edges[id];
    });
    targets.forEach(function (to) { edge(from, link, to); });
  }

  function list(value) {
    return Array.isArray(value) ? value.filter(function (v) { return typeof v === "string"; }) : [];
  }

  function access(n, record, operation, when) {
    var p = record.payload;
    n.accesses.push({ time: record.time, operation: operation, station: p.station, pass: p.pass,
      tool_call_id: p.tool_call_id });
    if (operation === "read") n.read = Math.max(n.read, when);
    else n.write = Math.max(n.write, when);
    active[n.id] = true;
  }

  function written(record, when) {
    var p = record.payload;
    if (p.table === "tool_calls") {
      (p.rows || []).forEach(function (row) {
        if (row.tool === "read" && !row.error && row.arguments) fill(row.arguments.id);
      });
      return;
    }
    var table = TABLES[p.table];
    if (!table) return;
    (p.rows || []).forEach(function (row) {
      var n = node(String(row[table.key]), table.type);
      n.history.push({ operation: p.operation, row: row });
      if (p.table !== "statements" || p.operation === "insert") n.row = row;
      if (p.table === "statements" && p.operation === "insert") {
        n.retired = row.status === "retired";
        links(n.id, "supported_by", list(row.support));
      }
      if (p.table === "components") links(n.id, "part_of", [row.record_id]);
      if (p.table === "work_orders") links(n.id, "because", list(row.reason));
      if (p.table === "information") links(n.id, "from", row.work_order_id ? [row.work_order_id] : []);
      access(n, record, p.operation, when);
    });
  }

  View.on("reset", function () {
    model = fresh();
    active = {};
    laidOut = false;
    if (cy) cy.elements().remove();
  });

  View.on("record", function (record, when) {
    var p = record.payload || {};
    model.changed += 1;
    if (record.event === "store_write") written(record, when);
    if (record.event === "store_read" && TABLES[p.table]) {
      (p.ids || []).forEach(function (id) {
        var n = model.nodes[id];
        if (n) access(n, record, "read", when);
      });
    }
    if (record.event === "step" && p.step === "truth_evidence") list((p.produced || {}).statement_ids).forEach(fill);
    if (record.event === "step" && p.step === "decide") list((p.produced || {}).reason).forEach(fill);
    if (record.event === "brief") {
      list(p.items).forEach(function (id) {
        fill(id);
        edge(p.work_order_id, "given", id);
      });
    }
  });

  // The drawing.

  var cy = null;

  function colour(name) {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  }

  function style() {
    return [
      { selector: "node", style: {
        "label": "data(id)", "font-size": 7, "color": colour("--muted"), "text-valign": "bottom",
        "text-margin-y": 2, "width": 16, "height": 16,
        "background-color": "mapData(fill, 0, 1, " + colour("--pale") + ", " + colour("--strong") + ")",
        "border-width": "mapData(ring, 0, 1, 0, 5)", "border-color": colour("--read"),
        "border-opacity": "data(ring)" } },
      { selector: "node[type = 'record']", style: { "shape": "round-rectangle" } },
      { selector: "node[type = 'component']", style: { "shape": "ellipse", "width": 11, "height": 11 } },
      { selector: "node[type = 'statement']", style: { "shape": "diamond", "width": 19, "height": 19 } },
      { selector: "node[type = 'work_order']", style: { "shape": "hexagon", "width": 24, "height": 24 } },
      { selector: "node.write", style: { "border-color": colour("--write") } },
      { selector: "node.retired", style: { "opacity": 0.35 } },
      { selector: "node:selected", style: { "color": colour("--ink"), "font-size": 9, "font-weight": 600 } },
      { selector: "edge", style: {
        "width": 1, "line-color": colour("--line"), "target-arrow-shape": "triangle",
        "target-arrow-color": colour("--line"), "arrow-scale": 0.5, "curve-style": "bezier" } },
      { selector: "edge[link = 'given']", style: { "line-style": "dashed" } },
    ];
  }

  function start() {
    cy = cytoscape({ container: document.getElementById("graph"), style: style(),
      wheelSensitivity: 0.3, minZoom: 0.1, maxZoom: 4 });
    cy.on("tap", "node", function (event) {
      chosen = event.target.id();
      drawDetail();
    });
    window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", function () {
      cy.style(style());
    });
  }

  // A number from an id, the same each time: the angle of a new node around its neighbour.
  function hash(text) {
    var value = 0;
    for (var i = 0; i < text.length; i += 1) value = (value * 31 + text.charCodeAt(i)) % 100003;
    return value;
  }

  function near(id) {
    var angle = (hash(id) % 360) * Math.PI / 180;
    var neighbour = null;
    Object.keys(model.edges).some(function (key) {
      var e = model.edges[key];
      var other = e.from === id ? e.to : (e.to === id ? e.from : null);
      if (other && cy.getElementById(other).nonempty()) neighbour = cy.getElementById(other);
      return neighbour !== null;
    });
    var at = neighbour ? neighbour.position() : { x: 0, y: 0 };
    var distance = neighbour ? 36 : 120;
    return { x: at.x + Math.cos(angle) * distance, y: at.y + Math.sin(angle) * distance };
  }

  function ratio(n) {
    return model.maxFill > 0 ? Math.sqrt(n.fill / model.maxFill) : 0;
  }

  function sync() {
    var added = [];
    cy.batch(function () {
      Object.keys(model.nodes).forEach(function (id, index) {
        var n = model.nodes[id];
        var element = cy.getElementById(id);
        if (element.empty()) {
          var position = laidOut ? near(id)
            : { x: Math.cos(index) * (40 + index * 3), y: Math.sin(index) * (40 + index * 3) };
          element = cy.add({ group: "nodes", data: { id: id, type: n.type, fill: 0, ring: 0 }, position: position });
          added.push(element);
        }
        element.data("fill", ratio(n));
        if (n.retired) element.addClass("retired"); else element.removeClass("retired");
      });
      cy.edges().forEach(function (e) {
        if (!model.edges[e.id()]) e.remove();
      });
      Object.keys(model.edges).forEach(function (id) {
        var e = model.edges[id];
        if (cy.getElementById(id).nonempty()) return;
        if (cy.getElementById(e.from).empty() || cy.getElementById(e.to).empty()) return;
        cy.add({ group: "edges", data: { id: id, source: e.from, target: e.to, link: e.link } });
      });
    });
    if (!laidOut && cy.nodes().nonempty()) {
      cy.layout({ name: "cose", animate: false, randomize: false, fit: true, padding: 20,
        idealEdgeLength: function () { return 40; } }).run();
      laidOut = true;
    }
    return added;
  }

  function count() {
    var by = { record: 0, component: 0, statement: 0, work_order: 0 };
    Object.keys(model.nodes).forEach(function (id) { by[model.nodes[id].type] += 1; });
    document.getElementById("count").textContent = by.record + " records · " + by.component +
      " parts · " + by.statement + " statements · " + by.work_order + " work orders";
  }

  // The rings, on the view's clock: each node's newest read or write, fading over 3 s.
  function rings() {
    var clock = View.clock();
    Object.keys(active).forEach(function (id) {
      var n = model.nodes[id];
      var element = cy.getElementById(id);
      if (!n || element.empty() || clock === null) {
        delete active[id];
        return;
      }
      var read = 1 - (clock - n.read) / FADE_MS;
      var write = 1 - (clock - n.write) / FADE_MS;
      var value = Math.max(0, Math.min(1, Math.max(read, write)));
      if (value <= 0) delete active[id];
      if (Math.abs((element.data("ring") || 0) - value) > 0.02 || value === 0) element.data("ring", value);
      if (write >= read) element.addClass("write"); else element.removeClass("write");
    });
    window.requestAnimationFrame(rings);
  }

  function drawDetail() {
    var section = document.getElementById("detail");
    if (!chosen) return;
    var n = model.nodes[chosen];
    section.textContent = "";
    if (!n) {
      section.appendChild(View.h("p", { class: "empty", text: chosen + " is not in the store at this moment." }));
      return;
    }
    var reads = n.accesses.filter(function (a) { return a.operation === "read"; }).length;
    section.appendChild(View.h("h2", {}, [n.id + " ", View.h("small", { text: n.type.replace("_", " ") +
      " · chosen " + n.fill + " times · " + reads + " reads · " + (n.accesses.length - reads) + " writes" +
      (n.retired ? " · retired" : "") })]));
    section.appendChild(View.block("The item", n.row));
    if (n.history.length > 1) {
      section.appendChild(View.h("details", {}, [View.h("summary", { text: "Every write of it, " + n.history.length }),
        View.h("pre", { text: View.json(n.history) })]));
    }
    var table = View.h("table", { class: "accesses" }, [View.h("thead", {}, [View.h("tr", {}, [
      View.h("th", { text: "time" }), View.h("th", { text: "read or write" }), View.h("th", { text: "station" }),
      View.h("th", { text: "pass" }), View.h("th", { text: "tool call" })])])]);
    var body = View.h("tbody");
    n.accesses.forEach(function (a) {
      body.appendChild(View.h("tr", {}, [View.h("td", { text: a.time }), View.h("td", { class: a.operation, text: a.operation }),
        View.h("td", { text: a.station }), View.h("td", { text: String(a.pass) }), View.h("td", { text: a.tool_call_id || "–" })]));
    });
    table.appendChild(body);
    section.appendChild(View.h("h3", { text: "Every read and write" }));
    section.appendChild(table);
  }

  View.on("drawn", function () {
    if (!cy) start();
    sync();
    count();
    var clock = View.clock();
    Object.keys(model.nodes).forEach(function (id) {
      var n = model.nodes[id];
      if (clock !== null && Math.max(n.read, n.write) > clock - FADE_MS) active[id] = true;
    });
    drawDetail();
  });

  start();
  count();
  window.requestAnimationFrame(rings);
})();
