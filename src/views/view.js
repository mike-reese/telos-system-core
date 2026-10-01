// The input of a view: the system's stdout lines, by two messages from the parent window.
// `reset` forgets every line; `lines` brings more, in the order the system wrote them. The
// picture is a function of the lines since the last reset, and nothing is sent back. The view's
// clock is the `time` of the newest line plus the wall time since that line arrived.
var View = (function () {
  "use strict";
  var handlers = { reset: function () {}, record: function () {}, drawn: function () {} };
  var newest = null;
  var arrived = 0;

  // A record's `time` in milliseconds. A browser reads three digits of a fraction.
  function time(text) {
    if (typeof text !== "string") return NaN;
    return Date.parse(text.replace(/(\.\d{3})\d+/, "$1"));
  }

  window.addEventListener("message", function (event) {
    var message = event.data;
    if (!message || typeof message !== "object") return;
    if (message.kind === "reset") {
      newest = null;
      handlers.reset();
      handlers.drawn();
      return;
    }
    if (message.kind !== "lines" || !Array.isArray(message.lines)) return;
    message.lines.forEach(function (line) {
      var record;
      try { record = JSON.parse(line); } catch (error) { return; }
      if (!record || typeof record.event !== "string") return;
      var when = time(record.time);
      if (!isNaN(when)) {
        newest = when;
        arrived = performance.now();
      }
      handlers.record(record, when);
    });
    handlers.drawn();
  });

  // One element, with its attributes and its children: strings or elements.
  function h(tag, attributes, children) {
    var element = document.createElement(tag);
    Object.keys(attributes || {}).forEach(function (name) {
      if (name === "text") element.textContent = attributes[name];
      else if (attributes[name] !== null && attributes[name] !== undefined) element.setAttribute(name, attributes[name]);
    });
    (children || []).forEach(function (child) {
      if (child === null || child === undefined) return;
      element.appendChild(typeof child === "string" ? document.createTextNode(child) : child);
    });
    return element;
  }

  return {
    on: function (name, handler) { handlers[name] = handler; },
    clock: function () { return newest === null ? null : newest + (performance.now() - arrived); },
    time: time,
    json: function (value) { return JSON.stringify(value, null, 2); },
    h: h,
    // A block of text, whole, under a title.
    block: function (title, value) {
      var text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
      return h("div", {}, [h("h3", { text: title }), h("pre", { text: text })]);
    },
    number: function (value) { return Math.round(value || 0).toLocaleString("en-US"); },
    seconds: function (value) { return (value || 0).toFixed(value >= 10 ? 0 : 1) + " s"; },
  };
})();
