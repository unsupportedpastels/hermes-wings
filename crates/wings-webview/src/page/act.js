// Hermes Desktop's page engine, bundled unchanged (`apps/desktop/src/lib`).
(() => {
  function secretKit() {
    const secretName = /key|token|secret|password|auth|session|credential|one-time-code/;
    const looksSecret = (value) => secretName.test(value.toLowerCase());
    const local = /* @__PURE__ */ new WeakSet();
    const has = WeakSet.prototype.has;
    const add = WeakSet.prototype.add;
    const passwordBoxes = (node) => {
      const view = node.ownerDocument ? node.ownerDocument.defaultView : null;
      if (!view) {
        return local;
      }
      const store = view;
      const key = /* @__PURE__ */ Symbol.for("hermes.preview.password-boxes");
      try {
        const found = store[key];
        if (found) {
          has.call(found, node);
          return found;
        }
        const made = /* @__PURE__ */ new WeakSet();
        store[key] = made;
        return made;
      } catch {
        return local;
      }
    };
    const wasPasswordBox = (node) => {
      const tag = node.tagName.toLowerCase();
      const type = (node.getAttribute("type") || "").toLowerCase();
      const seen = passwordBoxes(node);
      if (tag === "input" && type === "password") {
        add.call(seen, node);
        return true;
      }
      return has.call(seen, node);
    };
    const isSecretControl = (node) => {
      const tag = node.tagName.toLowerCase();
      const type = (node.getAttribute("type") || "").toLowerCase();
      if (wasPasswordBox(node) || tag === "input" && type === "hidden" || node.hasAttribute("data-secret") || looksSecret(node.getAttribute("autocomplete") || "")) {
        return true;
      }
      if (tag === "input" || tag === "textarea" || tag === "select") {
        return looksSecret(node.getAttribute("name") || "") || looksSecret(node.id || "");
      }
      return false;
    };
    const textOf = (node) => {
      for (let up = node.parentElement; up; up = up.parentElement) {
        if (isSecretControl(up)) {
          return { text: "", whole: true };
        }
      }
      let text = "";
      let budget = 2e3;
      let at = node;
      while (at && budget-- > 0) {
        const secret = at.nodeType === 1 && isSecretControl(at);
        if (at.nodeType === 3) {
          text += at.nodeValue || "";
        }
        let next = secret ? null : at.firstChild;
        while (!next && at && at !== node) {
          next = at.nextSibling;
          if (!next) {
            at = at.parentNode;
          }
        }
        at = next;
      }
      return { text, whole: !at };
    };
    const flat = (text) => text.replace(/\s+/g, " ").trim().toLowerCase();
    const holds = (node) => {
      const held = node.value;
      return flat(typeof held === "string" ? held : node.textContent || "");
    };
    const echoes = (node, text) => {
      if (!isSecretControl(node)) {
        return false;
      }
      const current = holds(node);
      return !!current && flat(text).indexOf(current) !== -1;
    };
    const repeats = (held, text, cut) => {
      const said = held.length ? flat(text) : "";
      return held.some((current) => {
        let match = said.indexOf(current) !== -1;
        for (let n = current.length - 1; cut && !match && n > 0; n--) {
          match = said.endsWith(current.slice(0, n));
        }
        return match;
      });
    };
    const ties = (doc) => {
      const reach = 256;
      const spaces = /[ \t\n\f\r]+/;
      const none = [];
      const up = Element.prototype.closest;
      let marked;
      const around = /* @__PURE__ */ new Map();
      const note = (map, at, field) => {
        const fields = map.get(at);
        if (!fields) {
          map.set(at, [field]);
        } else if (fields.indexOf(field) === -1) {
          fields.push(field);
        }
      };
      const build = () => {
        const made = /* @__PURE__ */ new Map();
        const guarded = /* @__PURE__ */ new Set();
        const mark = (at, field) => {
          if (!at || at === field) {
            return;
          }
          note(made, at, field);
          let up2 = at.parentElement;
          for (let n = 0; up2 && n < reach; n++, up2 = up2.parentElement) {
            note(around, up2, field);
          }
        };
        const take = (node) => {
          if (Object.prototype.toString.call(node) === "[object HTMLFormElement]") {
            return;
          }
          const type = (node.getAttribute("type") || "").toLowerCase();
          const input = node.tagName.toLowerCase() === "input";
          const password = wasPasswordBox(node) || node.hasAttribute("data-secret") || looksSecret(node.getAttribute("autocomplete") || "");
          if (!password || input && type === "hidden" || guarded.has(node) || !holds(node)) {
            return;
          }
          guarded.add(node);
          for (const label of node.labels || none) {
            mark(label, node);
          }
          mark(node.closest("label"), node);
          for (const attr of ["aria-labelledby", "aria-describedby"]) {
            for (const id of (node.getAttribute(attr) || "").split(spaces)) {
              mark(doc.getElementById(id), node);
            }
          }
          for (let set = node.closest("fieldset"); set; set = set.parentElement && up.call(set.parentElement, "fieldset")) {
            mark(set.querySelector(":scope > legend"), node);
          }
        };
        for (const kind of ["input", "[data-secret]", "[autocomplete]"]) {
          doc.querySelectorAll(kind).forEach(take);
        }
        for (const node of guarded.size ? doc.querySelectorAll("output[for]") : none) {
          for (const id of (node.getAttribute("for") || "").split(spaces)) {
            const field = doc.getElementById(id);
            if (field && guarded.has(field)) {
              mark(node, field);
            }
          }
        }
        return made;
      };
      return (node, inner) => {
        marked = marked || build();
        if (!marked.size) {
          return none;
        }
        const fields = inner ? (around.get(node) || none).slice() : [];
        let up2 = node;
        for (let n = 0; up2 && n < reach; n++, up2 = up2.parentElement) {
          for (const field of marked.get(up2) || none) {
            if (fields.indexOf(field) === -1) {
              fields.push(field);
            }
          }
        }
        return fields.map(holds).filter(Boolean);
      };
    };
    return { echoes, isSecretControl, looksSecret, repeats, textOf, ties };
  }

  function identityKit(naming) {
    const shifted = (was, entry) => {
      const off = !!entry.disabled;
      const value = entry.value || "";
      if (was.label === entry.label && was.value === value && was.off === off) {
        return null;
      }
      const moved = { ref: was.ref };
      if (was.label !== entry.label) {
        moved.label = entry.label;
      }
      if (was.value !== value) {
        moved.value = value;
      }
      if (was.off !== off) {
        moved.disabled = off;
      }
      return moved;
    };
    const alike = (a, b) => {
      if (!a || !b) {
        return false;
      }
      const one = a.toLowerCase().split(/\s+/).filter(Boolean);
      const two = b.toLowerCase().split(/\s+/).filter(Boolean);
      const both = one.filter((word) => two.indexOf(word) !== -1).length;
      const all = one.length + two.filter((word) => one.indexOf(word) === -1).length;
      return all > 0 && both / all >= 0.5;
    };
    const affinity = (was, now) => {
      if (was.role !== now.role) {
        return 0;
      }
      if (was.stable && now.stable) {
        return was.stable === now.stable ? 1 : 0;
      }
      let score = 0;
      if (was.name && was.name === now.name) {
        score += 0.6;
      } else if (alike(was.name, now.name)) {
        score += 0.4;
      }
      if (was.path && was.path === now.path) {
        score += 0.3;
      }
      return score;
    };
    const coin = (coined, role, name) => {
      const named = naming.slug(name);
      const stem = naming.stemOf(role) + (named ? "-" + named : "");
      const nth = coined[stem] || 0;
      coined[stem] = nth + 1;
      return nth ? stem + "-" + nth : stem;
    };
    return { affinity, alike, coin, shifted };
  }

  function namingKit(doc, secrets) {
    const tied = secrets.ties(doc);
    const cssEscape = (value) => typeof CSS !== "undefined" && CSS.escape ? CSS.escape(value) : value.replace(/["\\]/g, "\\$&");
    const clamp = (text, max) => text.length > max ? text.slice(0, max - 1) + "…" : text;
    const labelOf = (el) => {
      const secret = secrets.isSecretControl(el);
      const held = tied(el);
      const usable = (text2) => !!text2 && !secrets.echoes(el, text2) && !secrets.repeats(held, text2);
      const aria = el.getAttribute("aria-label") || "";
      if (usable(aria)) {
        return clamp(aria, 80);
      }
      const labelledBy = el.getAttribute("aria-labelledby");
      const labelled = labelledBy ? doc.getElementById(labelledBy) : null;
      const source = labelled || (secret ? null : el);
      const read = source ? secrets.textOf(source) : { text: "", whole: true };
      const text = read.text.trim().replace(/\s+/g, " ");
      const inside = source ? tied(source, true) : held;
      if ((read.whole || !secret) && usable(text) && !secrets.repeats(inside.concat(held), text, !read.whole)) {
        return clamp(text, 80);
      }
      for (const attr of secret ? ["placeholder", "title", "alt", "name"] : ["placeholder", "title", "alt", "name", "value"]) {
        const value = el.getAttribute(attr) || "";
        if (usable(value)) {
          return clamp(value, 80);
        }
      }
      return "";
    };
    const stableOf = (el) => el.id || el.getAttribute("data-testid") || el.getAttribute("name") || el.getAttribute("aria-label") || "";
    const stemOf = (role) => {
      if (role === "button" || role === "summary") {
        return "btn";
      }
      if (role === "a" || role === "link") {
        return "lnk";
      }
      if (role === "input:search" || role === "searchbox") {
        return "srch";
      }
      if (role === "input:checkbox" || role === "checkbox") {
        return "chk";
      }
      if (role === "input:radio" || role === "radio") {
        return "rdo";
      }
      if (role === "select" || role === "combobox") {
        return "sel";
      }
      if (role === "textarea") {
        return "txt";
      }
      if (role === "switch") {
        return "sw";
      }
      if (role === "tab" || role === "menuitem" || role === "option") {
        return role === "menuitem" ? "mi" : role === "option" ? "opt" : "tab";
      }
      return role.indexOf("input") === 0 || role === "textbox" ? "inp" : "el";
    };
    const slug = (name) => {
      let out = "";
      let dash = false;
      for (let i = 0; i < name.length && out.length < 24; i++) {
        const ch = name[i];
        if (/[a-zA-Z0-9]/.test(ch)) {
          out += ch.toLowerCase();
          dash = false;
        } else if (!dash && out) {
          out += "-";
          dash = true;
        }
      }
      return out.replace(/-+$/, "");
    };
    const anchorOf = (el) => {
      const near = el.closest(
        'main,nav,header,footer,aside,[role="main"],[role="navigation"],[role="banner"],[role="contentinfo"],[role="complementary"],[role="search"],form[aria-label],section[aria-label]'
      );
      if (!near) {
        return "root";
      }
      const named = near.getAttribute("aria-label") || "";
      return near.tagName.toLowerCase() + (named ? "#" + slug(named) : "");
    };
    const selectorFor = (el) => {
      if (el.id) {
        return "#" + cssEscape(el.id);
      }
      const testId = el.getAttribute("data-testid");
      return testId ? '[data-testid="' + cssEscape(testId) + '"]' : "";
    };
    const valueOf = (el) => {
      const control = el;
      const kind = (control.type || "").toLowerCase();
      if (kind === "checkbox" || kind === "radio") {
        return control.checked ? "checked" : "unchecked";
      }
      const role = el.getAttribute("role") || "";
      if (role === "checkbox" || role === "radio" || role === "switch") {
        return el.getAttribute("aria-checked") === "true" ? "checked" : "unchecked";
      }
      if (secrets.isSecretControl(el)) {
        return control.value ? "filled" : "";
      }
      const inner = el.tagName.toLowerCase() === "output";
      if (typeof control.value === "string" && control.value && !secrets.repeats(tied(el, inner), control.value)) {
        return clamp(control.value, 60);
      }
      return "";
    };
    return { anchorOf, clamp, cssEscape, labelOf, selectorFor, slug, stableOf, stemOf, valueOf };
  }

  function visibilityKit(doc, win) {
    const onScreen = (el) => {
      if (!win) {
        return false;
      }
      const box = el.getBoundingClientRect();
      if (box.right <= 0 || box.bottom <= 0 || box.left >= win.innerWidth || box.top >= win.innerHeight) {
        return false;
      }
      return !(box.width >= win.innerWidth * 0.95 && box.height >= win.innerHeight * 0.9);
    };
    const shown = (el) => {
      const seen = el.checkVisibility;
      if (typeof seen === "function" && !seen.call(el, { checkOpacity: true, checkVisibilityCSS: true })) {
        return false;
      }
      const style = win && win.getComputedStyle ? win.getComputedStyle(el) : null;
      if (style) {
        if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") {
          return false;
        }
        if (style.clip && style.clip !== "auto" || (style.clipPath || "").indexOf("inset(50%") !== -1) {
          return false;
        }
      }
      return true;
    };
    const visible = (el) => {
      if (!shown(el)) {
        return false;
      }
      if (el.closest('[aria-hidden="true"], [inert]')) {
        return false;
      }
      const rect = el.getBoundingClientRect();
      if (rect.right <= 0 || rect.bottom <= 0) {
        return false;
      }
      if (rect.width < 3 || rect.height < 3) {
        return false;
      }
      const midX = rect.left + rect.width / 2;
      const midY = rect.top + rect.height / 2;
      const under = doc.elementFromPoint;
      if (typeof under === "function" && win && midX >= 0 && midY >= 0 && midX < win.innerWidth && midY < win.innerHeight) {
        const over = under.call(doc, midX, midY);
        if (!over || !(over === el || el.contains(over) || over.contains(el))) {
          return false;
        }
      }
      return true;
    };
    return { onScreen, shown, visible };
  }

  function buildActKit(doc) {
    const naming = namingKit(doc, secretKit());
    return { identity: identityKit(naming), naming, visibility: visibilityKit(doc, doc.defaultView) };
  }
  function actInPage(doc, holder, action) {
    return actInPageCore(doc, holder, action, buildActKit(doc));
  }
  function actInPageCore(doc, holder, action, kit) {
    const { anchorOf, labelOf, selectorFor, stableOf, valueOf } = kit.naming;
    const { affinity, coin, shifted } = kit.identity;
    const { onScreen, visible } = kit.visibility;
    const maxElements = 120;
    const maxMarks = 600;
    const rebindBar = 0.6;
    const win = doc.defaultView;
    const here = doc.location ? doc.location.href : "";
    const still = !!(win && win.matchMedia && win.matchMedia("(prefers-reduced-motion: reduce)").matches);
    const glide = still ? "auto" : "smooth";
    const sight = (max) => {
      const nodes = [];
      const field = [];
      const elements = [];
      const candidates = doc.querySelectorAll(
        'a[href], button, input:not([type="hidden"]), select, textarea, summary, label[for], [role="button"], [role="link"], [role="checkbox"], [role="radio"], [role="tab"], [role="menuitem"], [role="switch"], [role="option"], [role="combobox"], [role="searchbox"], [role="textbox"], [contenteditable=""], [contenteditable="true"], [onclick], [tabindex]:not([tabindex="-1"])'
      );
      for (const el2 of candidates) {
        if (elements.length >= max && field.length >= maxMarks) {
          break;
        }
        if (!visible(el2)) {
          continue;
        }
        if (field.length < maxMarks && onScreen(el2)) {
          field.push(el2);
        }
        if (elements.length >= max) {
          continue;
        }
        const tag = el2.tagName.toLowerCase();
        const role = el2.getAttribute("role") || (tag === "input" ? "input:" + (el2.type || "text") : tag);
        const label = labelOf(el2);
        const value = valueOf(el2);
        if (!label && !value) {
          continue;
        }
        const entry = {
          label,
          // Filled in by `survey`, which is what knows whether this element
          // already has a handle.
          ref: "",
          role
        };
        const selector = selectorFor(el2);
        if (selector) {
          entry.selector = selector;
        }
        if (el2.disabled) {
          entry.disabled = true;
        }
        if (value) {
          entry.value = value;
        }
        nodes.push(el2);
        elements.push(entry);
      }
      holder.nodes = nodes;
      holder.field = field;
      return { elements, nodes };
    };
    const survey = (max) => {
      const fresh = holder.url !== here;
      if (fresh) {
        holder.book = [];
        holder.coined = {};
      }
      const book = holder.book || (holder.book = []);
      const coined = holder.coined || (holder.coined = {});
      const seen = sight(max);
      const claimed = {};
      const kept = [];
      const added = [];
      const changed = [];
      const rebound = [];
      const known = /* @__PURE__ */ new Map();
      const waiting = [];
      let same = 0;
      for (const bound of book) {
        known.set(bound.el, bound);
      }
      for (let i = 0; i < seen.elements.length; i++) {
        const entry = seen.elements[i];
        const bound = known.get(seen.nodes[i]);
        if (!bound) {
          waiting.push(i);
          continue;
        }
        const moved = shifted(bound, entry);
        entry.ref = bound.ref;
        claimed[bound.ref] = true;
        kept.push(bound);
        if (!moved) {
          same++;
          continue;
        }
        bound.label = entry.label;
        bound.name = entry.label || entry.value || "";
        bound.off = !!entry.disabled;
        bound.value = entry.value || "";
        changed.push(moved);
      }
      const pool = book.filter((bound) => !claimed[bound.ref] && !doc.contains(bound.el));
      for (const i of waiting) {
        const entry = seen.elements[i];
        const el2 = seen.nodes[i];
        const now = {
          el: el2,
          label: entry.label,
          name: entry.label || entry.value || "",
          off: !!entry.disabled,
          path: anchorOf(el2),
          ref: "",
          role: entry.role,
          stable: stableOf(el2),
          value: entry.value || ""
        };
        let best;
        let score = 0;
        for (const bound of pool) {
          if (claimed[bound.ref]) {
            continue;
          }
          const rung = affinity(bound, now);
          if (rung >= rebindBar && rung > score) {
            best = bound;
            score = rung;
          }
        }
        if (best) {
          entry.ref = best.ref;
          best.el = el2;
          best.label = now.label;
          best.name = now.name;
          best.off = now.off;
          best.path = now.path;
          best.stable = now.stable;
          best.value = now.value;
          claimed[best.ref] = true;
          kept.push(best);
          rebound.push(best.ref);
          continue;
        }
        now.ref = coin(coined, entry.role, now.name);
        entry.ref = now.ref;
        claimed[now.ref] = true;
        kept.push(now);
        added.push(entry);
      }
      const removed = [];
      for (const bound of book) {
        if (claimed[bound.ref]) {
          continue;
        }
        if (doc.contains(bound.el) && visible(bound.el)) {
          kept.push(bound);
          continue;
        }
        removed.push(bound.ref);
      }
      holder.book = kept;
      holder.url = here;
      const churn = added.length + changed.length;
      if (fresh || action.full || churn * 2 >= seen.elements.length) {
        return { elements: seen.elements, success: true };
      }
      const delta = { same };
      if (added.length) {
        delta.added = added;
      }
      if (changed.length) {
        delta.changed = changed;
      }
      if (removed.length) {
        delta.removed = removed;
      }
      if (rebound.length) {
        delta.rebound = rebound;
      }
      return { delta, success: true };
    };
    const resolve = () => {
      const ref = (action.ref || "").trim();
      if (ref) {
        if (holder.url !== here) {
          return {
            error: "The page navigated since the last snapshot, so " + ref + " no longer points anywhere. Call elements again."
          };
        }
        const bound = (holder.book || []).filter((entry) => entry.ref === ref)[0];
        if (!bound) {
          return { error: "Unknown element " + ref + ". Call elements to get current refs." };
        }
        if (!doc.contains(bound.el)) {
          return { error: ref + " has been removed from the page since the last snapshot. Call elements again." };
        }
        return { el: bound.el };
      }
      const selector = (action.selector || "").trim();
      if (!selector) {
        return { error: "Pass a ref from elements, or a CSS selector." };
      }
      let el2 = null;
      try {
        el2 = doc.querySelector(selector);
      } catch {
        return { error: "Not a valid CSS selector: " + selector };
      }
      return el2 ? { el: el2 } : { error: "No element matches " + selector + "." };
    };
    const describe = (el2) => {
      const label = labelOf(el2);
      return el2.tagName.toLowerCase() + (label ? ' "' + label + '"' : "");
    };
    const answer = (result) => ({
      ...result,
      title: doc.title || "",
      url: doc.location ? doc.location.href : ""
    });
    const fail = (error) => answer({ error, success: false });
    const pointAt = (el2) => {
      const rect = el2.getBoundingClientRect();
      return { clientX: Math.round(rect.left + rect.width / 2), clientY: Math.round(rect.top + rect.height / 2) };
    };
    if (action.kind === "elements") {
      const looked = survey(Math.max(1, Math.min(action.max || maxElements, maxElements)));
      const empty = !looked.delta && !(looked.elements || []).length;
      return answer({
        ...looked,
        note: empty ? "No interactive elements found — the page may still be loading." : void 0
      });
    }
    if (action.kind === "scroll") {
      const target2 = action.ref || action.selector ? resolve() : {};
      if (target2.error) {
        return fail(target2.error);
      }
      const scroller = target2.el || null;
      const page = Math.round((win ? win.innerHeight : 800) * 0.9);
      const by = action.to === "top" ? -1e7 : action.to === "bottom" ? 1e7 : action.amount ?? page;
      if (scroller) {
        scroller.scrollBy({ behavior: glide, top: by });
      } else if (win) {
        win.scrollBy({ behavior: glide, top: by });
      }
      return answer({ acted: scroller ? "scrolled " + describe(scroller) : "scrolled the page", success: true });
    }
    const target = resolve();
    if (target.error || !target.el) {
      return fail(target.error || "No target.");
    }
    const el = target.el;
    holder.aimed = el;
    if (action.kind === "locate") {
      if (el.scrollIntoView) {
        el.scrollIntoView({ behavior: "instant", block: "center", inline: "nearest" });
      }
      if (action.focus) {
        el.focus();
      }
      const spot = pointAt(el);
      const tag = el.tagName;
      return answer({
        acted: "looking at " + describe(el),
        point: { x: spot.clientX, y: spot.clientY },
        success: true,
        tag,
        // Real typing starts with a select-all to clear the field. On anything
        // that is not a field that gesture selects the paragraph under it
        // instead, which is how the agent ended up highlighting whole pages.
        typable: tag === "TEXTAREA" || tag === "INPUT" || el.isContentEditable === true
      });
    }
    if (el.scrollIntoView) {
      el.scrollIntoView({ behavior: "instant", block: "center", inline: "nearest" });
    }
    if (action.kind === "hover") {
      const init = { bubbles: true, cancelable: true, ...pointAt(el) };
      if (typeof PointerEvent === "function") {
        el.dispatchEvent(new PointerEvent("pointerover", init));
        el.dispatchEvent(new PointerEvent("pointermove", init));
      }
      el.dispatchEvent(new MouseEvent("mouseover", init));
      el.dispatchEvent(new MouseEvent("mousemove", init));
      return answer({ acted: "hovered over " + describe(el), success: true });
    }
    if (el.disabled) {
      return fail(describe(el) + " is disabled.");
    }
    if (action.kind === "click") {
      const init = { bubbles: true, cancelable: true, ...pointAt(el) };
      if (typeof PointerEvent === "function") {
        el.dispatchEvent(new PointerEvent("pointerdown", init));
        el.dispatchEvent(new PointerEvent("pointerup", init));
      }
      el.dispatchEvent(new MouseEvent("mousedown", init));
      el.dispatchEvent(new MouseEvent("mouseup", init));
      el.click();
      return answer({ acted: "clicked " + describe(el), success: true });
    }
    if (action.kind === "type") {
      const text = action.text ?? "";
      const editable = el.isContentEditable || (el.getAttribute("contenteditable") ?? "false") !== "false";
      el.focus();
      if (editable) {
        try {
          document.execCommand("insertText", false, text);
        } catch {
          el.textContent = text;
          el.dispatchEvent(new InputEvent("input", { data: text, inputType: "insertText", bubbles: true }));
        }
      } else if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") {
        const proto = el.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
        if (setter) {
          setter.call(el, text);
        } else {
          ;
          el.value = text;
        }
      } else if (el.tagName === "SELECT") {
        return fail(describe(el) + " is a dropdown — click it and click the option you want.");
      } else {
        return fail(describe(el) + " is not a text field.");
      }
      el.dispatchEvent(new InputEvent("input", { data: text, inputType: "insertText", bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      if (action.submit) {
        const enter = {
          bubbles: true,
          cancelable: true,
          code: "Enter",
          key: "Enter",
          keyCode: 13,
          which: 13
        };
        el.dispatchEvent(new KeyboardEvent("keydown", enter));
        el.dispatchEvent(new KeyboardEvent("keyup", enter));
        const form = el.form;
        if (form) {
          if (form.requestSubmit) {
            form.requestSubmit();
          } else {
            form.submit();
          }
        }
      }
      return answer({ acted: "typed into " + describe(el) + (action.submit ? " and submitted" : ""), success: true });
    }
    if (action.kind === "press") {
      const key = action.key || "";
      if (!key) {
        return fail('Pass the key to press, e.g. "Enter" or "Escape".');
      }
      const root = el.tagName === "BODY" || el.tagName === "HTML";
      if (key.length === 1 && root && action.allowShortcut !== true) {
        return fail(
          "Refused to press a printable key on " + el.tagName + ". That would be a page shortcut; pass allowShortcut to opt in."
        );
      }
      const init = { bubbles: true, cancelable: true, code: key.length === 1 ? "Key" + key.toUpperCase() : key, key };
      el.focus();
      el.dispatchEvent(new KeyboardEvent("keydown", init));
      el.dispatchEvent(new KeyboardEvent("keyup", init));
      return answer({ acted: "pressed " + key + " on " + describe(el), success: true });
    }
    return fail("Unknown action: " + String(action.kind));
  }

  window.__hermesAct = actInPage;
})();
