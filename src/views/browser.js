// The browser: the tab strip and the address bar from the `browser_page` records, the newest
// `browser_frame` of the tab shown, and the browser tool calls in order beside it, each with its
// arguments, its result, and its time. The tab shown is the one with the newest frame, unless a
// click on a tab picks another; a second click on it lets the newest frame lead again.
(function () {
  "use strict";
  var state = fresh();
  var picked = null;

  function fresh() {
    return { pages: {}, order: [], newest: null, frames: 0, calls: [], changed: 0, drawn: -1 };
  }

  View.on("reset", function () {
    state = fresh();
  });

  function page(id) {
    if (!state.pages[id]) {
      state.pages[id] = { id: id, url: "", title: "", open: true, frame: null, frames: 0 };
      state.order.push(id);
    }
    return state.pages[id];
  }

  View.on("record", function (record, when) {
    var p = record.payload || {};
    switch (record.event) {
      case "browser_page":
        var known = page(p.page_id);
        known.url = p.url || "";
        known.title = p.title || "";
        known.open = p.happened !== "closed";
        break;
      case "browser_frame":
        var shown = page(p.page_id);
        shown.frame = { data: p.data, metadata: p.metadata || {}, time: record.time };
        shown.frames += 1;
        state.frames += 1;
        state.newest = p.page_id;
        break;
      case "store_write":
        if (p.table !== "tool_calls") return;
        (p.rows || []).forEach(function (row) {
          // Playwright names each of its tools browser_*; the knowledge tools are not shown.
          if (String(row.tool || "").indexOf("browser_") === 0) state.calls.push(row);
        });
        break;
      default:
        return;
    }
    state.changed += 1;
  });

  function shownPage() {
    if (picked && state.pages[picked] && state.pages[picked].open) return state.pages[picked];
    if (state.newest && state.pages[state.newest] && state.pages[state.newest].open) return state.pages[state.newest];
    var open = state.order.map(function (id) { return state.pages[id]; }).filter(function (p) { return p.open; });
    return open.length ? open[open.length - 1] : null;
  }

  function drawTabs(shown) {
    var tabs = document.getElementById("tabs");
    tabs.textContent = "";
    state.order.forEach(function (id) {
      var p = state.pages[id];
      if (!p.open) return;
      var classes = "tab" + (shown && shown.id === id ? " shown" : "") + (picked === id ? " pinned" : "");
      var tab = View.h("button", { class: classes, type: "button", role: "tab", title: p.url,
        text: p.title || p.url || "new tab" });
      tab.addEventListener("click", function () {
        picked = picked === id ? null : id;
        state.drawn = -1;
        draw();
      });
      tabs.appendChild(tab);
    });
    if (!tabs.childNodes.length) tabs.appendChild(View.h("span", { class: "empty", text: "No page is open." }));
  }

  function drawScreen(shown) {
    document.getElementById("address").textContent = shown ? (shown.url || "about:blank") : "no page yet";
    var screen = document.getElementById("screen");
    var info = document.getElementById("frameinfo");
    if (!shown || !shown.frame) {
      screen.textContent = "";
      screen.appendChild(View.h("p", { class: "empty",
        text: shown ? "This page has sent no frame yet." : "No frame yet. A page sends a frame when it paints." }));
      info.textContent = "";
      return;
    }
    var image = screen.querySelector("img");
    if (!image) {
      screen.textContent = "";
      image = View.h("img", { alt: "The newest frame of the page" });
      screen.appendChild(image);
    }
    image.src = "data:image/jpeg;base64," + shown.frame.data;
    var m = shown.frame.metadata;
    info.textContent = shown.frames + " frames of this page, " + state.frames + " in all · newest at " +
      shown.frame.time + " · " + (m.deviceWidth || "?") + "×" + (m.deviceHeight || "?") +
      (m.scrollOffsetY ? " · scrolled " + Math.round(m.scrollOffsetY) + " px" : "");
  }

  function drawCalls() {
    var list = document.getElementById("calls");
    document.getElementById("callcount").textContent = state.calls.length ? "(" + state.calls.length + ")" : "";
    var open = {};
    list.querySelectorAll("details[open][data-key]").forEach(function (d) { open[d.getAttribute("data-key")] = true; });
    list.textContent = "";
    if (!state.calls.length) {
      list.appendChild(View.h("li", { class: "empty", text: "No browser tool call yet." }));
      return;
    }
    state.calls.forEach(function (row) {
      var head = [View.h("span", { class: "tool", text: row.tool }), " " + row.tool_call_id + " ",
        View.h("span", { class: "when", text: (row.started_at || "") + " · " +
          ((row.duration_ms || 0) / 1000).toFixed(2) + " s" })];
      if (row.error) head.push(View.h("span", { class: "bad", text: " · error" }));
      var details = View.h("details", { "data-key": row.tool_call_id }, [
        View.h("summary", {}, head),
        View.block("Arguments", row.arguments),
        row.error ? View.block("Error", row.error) : null,
        View.block("Result", resultOf(row.result)),
      ]);
      if (open[row.tool_call_id]) details.open = true;
      list.appendChild(View.h("li", {}, [details]));
    });
  }

  // The row keeps the result whole as JSON text; its text parts read best on their own.
  function resultOf(text) {
    if (typeof text !== "string") return text === null || text === undefined ? "none" : text;
    try {
      var value = JSON.parse(text);
      var parts = (value && value.content) || [];
      var texts = parts.filter(function (part) { return part.type === "text"; }).map(function (part) { return part.text; });
      var others = parts.filter(function (part) { return part.type !== "text"; });
      return texts.join("\n") + (others.length ? "\n\n" + JSON.stringify(others, null, 2) : "") || text;
    } catch (error) {
      return text;
    }
  }

  function draw() {
    if (state.drawn === state.changed) return;
    state.drawn = state.changed;
    var shown = shownPage();
    drawTabs(shown);
    drawScreen(shown);
    drawCalls();
  }

  View.on("drawn", draw);
  draw();
})();
