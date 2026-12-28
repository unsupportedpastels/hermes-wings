// Find in page. The page's own bar only searches chats, which Wings draws natively, and stays
// hidden over Settings. This one searches the page on screen in every web view, marks the matches
// without touching the page's elements, and also answers `findInPage`.
var FIND_ALL = "wings-find", FIND_ACTIVE = "wings-find-active";
var findListeners = [];
var findState = { query: "", hits: [], at: -1 };
var findBar = null;

function findMarks() { return typeof CSS !== "undefined" && CSS.highlights && typeof Highlight === "function" ? CSS.highlights : null; }

// What can be read: text that is drawn, outside the find bar and outside inert parts.
function findShown(el, seen) {
  if (!el || el === document.documentElement) { return true; }
  if (seen.has(el)) { return seen.get(el); }
  var tag = el.localName, style = null;
  var ok = !el.hasAttribute("inert") && !/^(script|style|noscript|template|textarea|select|title)$/.test(tag) && findShown(el.parentElement, seen);
  if (ok) {
    style = getComputedStyle(el);
    ok = style.display !== "none" && style.contentVisibility !== "hidden";
    // Text for screen readers only is clipped to a single pixel.
    if (ok && style.position === "absolute" && style.overflow === "hidden") {
      var box = el.getBoundingClientRect(); ok = box.width > 1 || box.height > 1;
    }
  }
  seen.set(el, ok);
  return ok;
}

// The nearest box that starts a new line: a match never runs from one into the next.
function findBlock(el, blocks) {
  if (!el || el === document.body) { return document.body; }
  if (blocks.has(el)) { return blocks.get(el); }
  var inline = /^(inline|contents)$/.test(getComputedStyle(el).display);
  var block = inline ? findBlock(el.parentElement, blocks) : el;
  blocks.set(el, block);
  return block;
}

// Lower case that keeps one unit per unit, so places in the text stay true.
function findFold(text) {
  var low = text.toLowerCase();
  if (low.length === text.length) { return low; }
  return Array.from(text, function (c) { var l = c.toLowerCase(); return l.length === c.length ? l : c; }).join("");
}

function findRanges(query) {
  var want = findFold(query).replace(/\s+/g, " "), out = [];
  if (!want || !document.body || typeof document.createTreeWalker !== "function") { return out; }
  var seen = new Map(), blocks = new Map(), walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  var text = "", spots = [], block = null, node;
  function flush() {
    for (var i = text.indexOf(want); i !== -1; i = text.indexOf(want, i + want.length)) {
      var from = spots[i], to = spots[i + want.length - 1], range = document.createRange();
      range.setStart(from[0], from[1]); range.setEnd(to[0], to[1] + 1);
      out.push(range);
    }
    text = ""; spots = [];
  }
  while ((node = walker.nextNode())) {
    var el = node.parentElement;
    if (!el || !findShown(el, seen) || getComputedStyle(el).visibility !== "visible") { continue; }
    var next = findBlock(el, blocks);
    if (next !== block) { flush(); block = next; }
    var low = findFold(node.data);
    for (var i = 0; i < low.length; i += 1) {
      var space = /\s/.test(low[i]);
      if (space && text.slice(-1) === " ") { continue; }
      text += space ? " " : low[i]; spots.push([node, i]);
    }
  }
  flush();
  return out;
}

function findPaint() {
  var marks = findMarks(), active = findState.hits[findState.at];
  if (marks) {
    if (!active) { marks.delete(FIND_ALL); marks.delete(FIND_ACTIVE); return; }
    var all = new Highlight(), one = new Highlight(active);
    findState.hits.forEach(function (r) { if (r !== active) { all.add(r); } });
    one.priority = 1; marks.set(FIND_ALL, all); marks.set(FIND_ACTIVE, one);
    return;
  }
  // Web views without highlights get a frame around the current match.
  if (findBar) {
    var box = active ? active.getBoundingClientRect() : null, frame = findBar.frame.style;
    frame.display = box && box.width ? "block" : "none";
    if (box) { frame.left = box.left + "px"; frame.top = box.top + "px"; frame.width = box.width + "px"; frame.height = box.height + "px"; }
  }
}

function findReveal() {
  var range = findState.hits[findState.at], el = range && range.startContainer.parentElement;
  if (!el) { return; }
  var box = range.getBoundingClientRect(), top = 0, bottom = window.innerHeight, left = 0, right = window.innerWidth;
  for (var p = el; p && p !== document.documentElement; p = p.parentElement) {
    if (/auto|scroll|hidden|clip/.test(getComputedStyle(p).overflow)) {
      var r = p.getBoundingClientRect();
      top = Math.max(top, r.top); bottom = Math.min(bottom, r.bottom); left = Math.max(left, r.left); right = Math.min(right, r.right);
    }
  }
  if (box.top < top || box.bottom > bottom || box.left < left || box.right > right) { el.scrollIntoView({ block: "center", inline: "nearest" }); }
}

function findReport() {
  var res = { activeMatchOrdinal: findState.at + 1, count: findState.hits.length };
  if (findBar) { findBar.count.textContent = findState.query ? res.activeMatchOrdinal + "/" + res.count : ""; }
  emitListeners(findListeners, res);
  return res;
}

// `step` is 1 or -1 for the next or previous match and 0 for a new search or a changed page.
function findRun(query, step) {
  var old = findState.hits[findState.at], same = query === findState.query;
  var hits = findRanges(query), at = hits.length ? 0 : -1;
  if (old && hits.length && old.startContainer.isConnected) {
    var where = hits.findIndex(function (r) { return r.compareBoundaryPoints(Range.START_TO_START, old) >= 0; });
    var exact = where !== -1 && hits[where].compareBoundaryPoints(Range.START_TO_START, old) === 0;
    at = where === -1 ? 0 : where;
    if (same && step > 0 && exact) { at = (at + 1) % hits.length; }
    if (same && step < 0) { at = ((where === -1 ? hits.length : where) - 1 + hits.length) % hits.length; }
  } else if (step < 0) { at = hits.length - 1; }
  findState = { query: query, hits: hits, at: at };
  if (step || !same) { findReveal(); }
  findPaint();
  return findReport();
}

function findClear() { findState = { query: "", hits: [], at: -1 }; findPaint(); }

function findCloseBar() {
  if (!findBar) { return; }
  var bar = findBar;
  findClear();
  findBar = null; bar.stop(); bar.host.remove();
  if (bar.back && bar.back.isConnected && typeof bar.back.focus === "function") { bar.back.focus({ preventScroll: true }); }
}

var FIND_CSS = ":host{all:initial;position:fixed;inset:0;z-index:2147483000;pointer-events:none;font-family:inherit}" +
  ".bar{position:absolute;top:0.5rem;right:1rem;pointer-events:auto;display:flex;align-items:center;gap:8px;padding:6px 8px;border-radius:8px;" +
  "border:1px solid var(--ui-stroke-tertiary);background:var(--ui-surface-background,Canvas);box-shadow:0 4px 6px -1px color-mix(in srgb,CanvasText 10%,transparent);font-size:12px}" +
  "input{all:unset;height:24px;width:160px;color:var(--ui-text-primary,CanvasText);font-size:12px}input::placeholder{color:var(--ui-text-tertiary)}" +
  ".count{min-width:3rem;text-align:center;font-size:11px;color:var(--ui-text-tertiary)}" +
  "button{all:unset;display:flex;align-items:center;justify-content:center;width:28px;height:28px;border-radius:4px;color:var(--ui-text-secondary,CanvasText)}" +
  "button:hover{background:var(--ui-control-hover-background)}button:focus-visible{outline:2px solid var(--ring,Highlight)}" +
  ".frame{position:absolute;display:none;outline:2px solid Highlight;border-radius:2px}";
var FIND_MARK_CSS = "::highlight(" + FIND_ALL + "){background-color:Mark;color:MarkText}::highlight(" + FIND_ACTIVE + "){background-color:Highlight;color:HighlightText}";

function findIcon(path, size, view) {
  var ns = "http://www.w3.org/2000/svg", svg = document.createElementNS(ns, "svg"), p = document.createElementNS(ns, "path");
  svg.setAttribute("width", size); svg.setAttribute("height", size); svg.setAttribute("viewBox", "0 0 " + view + " " + view);
  p.setAttribute("d", path); p.setAttribute("fill", "none"); p.setAttribute("stroke", "currentColor"); p.setAttribute("stroke-width", "1.5");
  svg.appendChild(p);
  return svg;
}

function findOpenBar() {
  if (findBar) { findBar.input.focus(); findBar.input.select(); return; }
  // Leaving first lets a field that saves when it is left do so.
  var back = document.activeElement;
  if (back && back !== document.body && typeof back.blur === "function") { back.blur(); }
  var text = B.findText || {}, make = function (tag, cls) { var el = document.createElement(tag); if (cls) { el.className = cls; } return el; };
  if (!document.getElementById("wings-find-marks")) {
    var css = make("style"); css.id = "wings-find-marks"; css.textContent = FIND_MARK_CSS; (document.head || document.documentElement).appendChild(css);
  }
  var host = make("div"), root = host.attachShadow({ mode: "open" }), style = make("style"), bar = make("div", "bar");
  host.id = "wings-find"; style.textContent = FIND_CSS; bar.setAttribute("role", "search");
  var input = make("input"), count = make("span", "count"), frame = make("div", "frame");
  input.type = "text"; input.placeholder = text.find || ""; input.setAttribute("aria-label", text.find || ""); input.autocomplete = "off"; input.spellcheck = false;
  count.setAttribute("aria-live", "polite");
  function button(label, icon, run) {
    var b = make("button"); b.type = "button"; b.title = label || ""; b.setAttribute("aria-label", label || "");
    b.appendChild(icon); b.addEventListener("click", run); return b;
  }
  bar.append(input, count,
    button(text.previous, findIcon("M4 10l4-4 4 4", 14, 16), function () { findRun(findState.query, -1); }),
    button(text.next, findIcon("M4 6l4 4 4-4", 14, 16), function () { findRun(findState.query, 1); }),
    button(text.close, findIcon("M1 1l10 10M11 1L1 11", 12, 12), findCloseBar));
  root.append(style, frame, bar);
  var timer = null, route = window.location.hash, later = function (ms, run) { clearTimeout(timer); timer = setTimeout(run, ms); };
  input.addEventListener("input", function () {
    if (!input.value) { clearTimeout(timer); findClear(); findReport(); return; }
    later(200, function () { findRun(input.value, 0); });
  });
  // Another page closes the bar; a page that changed is searched again.
  var watch = new MutationObserver(function () {
    if (window.location.hash !== route) { findCloseBar(); return; }
    if (findState.query && input.value === findState.query) { later(250, function () { findRun(findState.query, 0); }); }
  });
  // A dialog takes the keyboard back, or closes, when it hears that something outside it was used.
  ["focusin", "pointerdown", "mousedown", "click"].forEach(function (type) { host.addEventListener(type, function (ev) { ev.stopPropagation(); }); });
  var left = function (ev) { if (ev.relatedTarget === host) { ev.stopImmediatePropagation(); } };
  window.addEventListener("focusout", left, true);
  var moved = function () { if (!findMarks()) { findPaint(); } };
  window.addEventListener("scroll", moved, true); window.addEventListener("resize", moved);
  findBar = {
    host: host, input: input, count: count, frame: frame, back: back,
    stop: function () { clearTimeout(timer); watch.disconnect(); window.removeEventListener("focusout", left, true); window.removeEventListener("scroll", moved, true); window.removeEventListener("resize", moved); }
  };
  // Outside `body`, so that the bar is neither searched nor watched, and no dialog makes it inert.
  document.documentElement.appendChild(host);
  watch.observe(document.body, { childList: true, characterData: true, subtree: true });
  input.focus();
}

function findCombo(ev) {
  var mac = B.platform === "darwin", parts = [], key = ev.key === " " ? "space" : String(ev.key || "").toLowerCase();
  if (ev.metaKey || (ev.ctrlKey && !mac)) { parts.push("mod"); }
  if (ev.ctrlKey && mac) { parts.push("ctrl"); }
  if (ev.altKey) { parts.push("alt"); }
  if (ev.shiftKey) { parts.push("shift"); }
  // Other alphabets still have the letter of the physical key.
  if (!/^[\x21-\x7e]+$/.test(key) && /^Key[A-Z]$/.test(ev.code || "")) { key = ev.code.slice(3).toLowerCase(); }
  return parts.concat(key).join("+");
}

function findOpens(combo) {
  var own = null;
  try { own = JSON.parse(window.localStorage.getItem("hermes.desktop.keybinds") || "{}")["view.findInPage"]; } catch (_) {}
  var combos = Array.isArray(own) ? own : ["mod+f"];
  return combos.some(function (c) { return (B.platform === "darwin" ? c : String(c).replace(/\bctrl\b/g, "mod")) === combo; });
}

function findKey(ev) {
  if (ev.isComposing || ev.keyCode === 229 || document.querySelector('[data-slot="kbd"][data-variant="capturing"]')) { return; }
  var combo = findCombo(ev), open = Boolean(findBar), inBar = open && ev.target === findBar.host, run = null;
  if (findOpens(combo)) { run = findOpenBar; }
  else if (open && combo === "escape") { run = findCloseBar; }
  else if (open && (combo === "mod+g" || combo === "mod+shift+g")) { run = function () { findRun(findBar.input.value, ev.shiftKey ? -1 : 1); }; }
  else if (inBar && ev.composedPath()[0] === findBar.input && (combo === "enter" || combo === "shift+enter")) { run = function () { findRun(findBar.input.value, ev.shiftKey ? -1 : 1); }; }
  // The bar's text never reaches the page's own shortcuts.
  if (run || inBar) { ev.stopImmediatePropagation(); }
  if (run) { ev.preventDefault(); run(); }
}
if (typeof document !== "undefined" && typeof window.addEventListener === "function") { window.addEventListener("keydown", findKey, true); }

function buildFindBridge() {
  return {
    findInPage: function (query, options) {
      var o = options || {}, step = o.findNext ? (o.forward === false ? -1 : 1) : 0;
      return Promise.resolve({ count: findRun(String(query == null ? "" : query), step).count });
    },
    stopFindInPage: function () { findClear(); return Promise.resolve(); },
    onFoundInPage: function (cb) { return addListener(findListeners, cb); }
  };
}