/*
 * Chat overlay layer for the plugin host document (`window.__wingsChatOverlay`).
 *
 * The chat itself is native. This module owns one transparent element per visible chat
 * pane, tells contributions about that pane exactly as Hermes Desktop's `chat.overlay`
 * does, and passes what they ask for (clearance, focus, text effects, clickable areas)
 * to the native side. It never receives message or draft text.
 */
(function () {
  "use strict";
  if (window.__wingsChatOverlay) {
    return;
  }
  var HANDLER = "wingsChatOverlay";
  var AREA = "chat.overlay";
  var MAX_CLEARANCE = 120;
  var MAX_REGIONS = 64;
  var MAX_NODES = 1024;
  var FOCUS_SETTLE_MS = 300;
  var noop = function () {};
  // The page slows plugin frames down while it is out of sight. This module still has to
  // report what native needs to bring it back.
  var nextFrame = window.requestAnimationFrame.bind(window);
  var dropFrame = window.cancelAnimationFrame.bind(window);

  var root = null;
  var panes = new Map();
  var listeners = new Set();
  var paused = false;
  var teardown = null;
  var measureFrame = 0;
  var measureTimer = 0;
  var regionsAt = 0;
  /** A slowly moving control: native hears about it this often, or once it moved this far. */
  var REGION_PAUSE_MS = 100;
  var REGION_STEP_PX = 6;
  var lastRegions = "[]";
  var lastDemand = "";
  var askedFocusFor = null;
  var nextEffect = 1;

  function post(message) {
    var raw = JSON.stringify(message);
    if (typeof window.__wingsChatOverlayPost === "function") {
      window.__wingsChatOverlayPost(raw);
      return;
    }
    var wk = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers[HANDLER];
    if (wk && typeof wk.postMessage === "function") {
      wk.postMessage(raw);
    }
  }

  function guarded(fn, arg) {
    try {
      fn(arg);
    } catch (error) {
      console.error("[plugins] chat overlay listener failed", error);
    }
  }

  /* ---- one chat pane ---- */

  function createPane(id) {
    var element = document.createElement("div");
    element.setAttribute("data-wings-slot", AREA);
    element.style.cssText =
      "position:absolute;overflow:hidden;contain:layout paint;pointer-events:none;z-index:31";
    var pane = {
      id: id,
      element: element,
      state: null,
      owners: 0,
      activity: new Set(),
      requests: new Map(),
      clearance: 0,
      frame: 0,
      pointer: null,
      createOwner: function () {
        return createOwner(pane);
      },
      reserve: function (pixels) {
        return reserve(pane, pixels);
      }
    };
    return pane;
  }

  function emit(pane, activity) {
    Array.from(pane.activity).forEach(function (listener) {
      if (pane.activity.has(listener)) {
        guarded(listener, Object.assign({}, activity));
      }
    });
  }

  function cancelMove(pane) {
    if (pane.frame) {
      dropFrame(pane.frame);
      pane.frame = 0;
    }
  }

  function queuePointer(pane, x, y) {
    pane.pointer = { type: "pointer", x: x, y: y };
    if (!pane.frame && pane.activity.size) {
      pane.frame = nextFrame(function () {
        pane.frame = 0;
        emit(pane, pane.pointer);
      });
    }
  }

  /** Reserves are alternatives, not stacked rows: the largest one wins. */
  function reserve(pane, pixels) {
    if (!Number.isFinite(pixels) || pixels <= 0) {
      return noop;
    }
    var key = {};
    pane.requests.set(key, Math.min(MAX_CLEARANCE, pixels));
    publishClearance(pane);
    return function () {
      if (pane.requests.delete(key)) {
        publishClearance(pane);
      }
    };
  }

  function publishClearance(pane) {
    var next = Math.max.apply(null, [0].concat(Array.from(pane.requests.values())));
    if (next !== pane.clearance) {
      pane.clearance = next;
      if (panes.get(pane.id) === pane) {
        post({ type: "clearance", pane: pane.id, pixels: next });
      }
    }
  }

  /** A registration owns only its own subscriptions and its most recent effect. */
  function createOwner(pane) {
    var subscriptions = new Set();
    var cancel = null;
    var scattering = false;
    var active = true;
    var mounted = 0;
    var actions = {
      focusComposer: function () {
        if (active) {
          post({ type: "focusComposer", pane: pane.id });
        }
      },
      onActivity: function (listener) {
        if (!active) {
          return noop;
        }
        var notify = function (activity) {
          listener(activity);
        };
        var off = function () {
          subscriptions.delete(off);
          if (pane.activity.delete(notify)) {
            if (!pane.activity.size) {
              cancelMove(pane);
            }
            publishDemand();
          }
        };
        pane.activity.add(notify);
        subscriptions.add(off);
        publishDemand();
        return off;
      },
      playTextEffect: function (options) {
        if (!active) {
          return noop;
        }
        if (cancel) {
          cancel();
        }
        scattering = options.mode === "scatter";
        cancel = startEffect(pane, options);
        return cancel;
      }
    };
    return {
      actions: actions,
      cancelScatter: function () {
        if (scattering && cancel) {
          cancel();
        }
      },
      mount: function () {
        active = true;
        mounted += 1;
        pane.owners += 1;
        publishDemand();
        var done = false;
        return function () {
          if (done) {
            return;
          }
          done = true;
          mounted -= 1;
          pane.owners -= 1;
          if (!mounted) {
            active = false;
            if (cancel) {
              cancel();
            }
            Array.from(subscriptions).forEach(function (off) {
              off();
            });
          }
          publishDemand();
        };
      }
    };
  }

  function startEffect(pane, options) {
    if (!Number.isFinite(options.x + options.y) || panes.get(pane.id) !== pane) {
      return noop;
    }
    var id = nextEffect++;
    var positive = function (value) {
      return Number.isFinite(value) && value > 0 ? value : null;
    };
    post({
      type: "textEffect",
      pane: pane.id,
      id: id,
      mode: options.mode === "scatter" ? "scatter" : "ripple",
      x: options.x,
      y: options.y,
      radius: positive(options.radius),
      durationMs: positive(options.durationMs)
    });
    var done = false;
    return function () {
      if (!done) {
        done = true;
        post({ type: "cancelTextEffect", id: id });
      }
    };
  }

  /* ---- what the native side has to send ---- */

  function publishDemand() {
    if (!root) {
      return;
    }
    var used = false;
    var activity = false;
    panes.forEach(function (pane) {
      used = used || pane.owners > 0 || pane.element.childElementCount > 0;
      activity = activity || pane.activity.size > 0;
    });
    var next = used + ":" + activity;
    if (next !== lastDemand) {
      lastDemand = next;
      post({ type: "demand", used: used, activity: activity });
    }
  }

  /* ---- clickable areas ---- */

  function intersect(box, bounds) {
    var left = Math.max(box.left, bounds.left);
    var top = Math.max(box.top, bounds.top);
    var right = Math.min(box.right, bounds.right);
    var bottom = Math.min(box.bottom, bounds.bottom);
    return right - left > 0.5 && bottom - top > 0.5 ? [left, top, right - left, bottom - top] : null;
  }

  function covers(outer, inner) {
    return (
      outer[0] <= inner[0] &&
      outer[1] <= inner[1] &&
      outer[0] + outer[2] >= inner[0] + inner[2] &&
      outer[1] + outer[3] >= inner[1] + inner[3]
    );
  }

  function collectRegions() {
    var regions = [];
    var budget = MAX_NODES;
    panes.forEach(function (pane) {
      var bounds = pane.element.getBoundingClientRect();
      var walker = document.createTreeWalker(pane.element, NodeFilter.SHOW_ELEMENT);
      for (var node = walker.nextNode(); node && budget > 0; node = walker.nextNode()) {
        budget -= 1;
        var style = getComputedStyle(node);
        if (style.pointerEvents === "none" || style.visibility !== "visible" || node.closest("[inert]")) {
          continue;
        }
        var rect = intersect(node.getBoundingClientRect(), bounds);
        if (rect && !regions.some(function (known) { return covers(known, rect); })) {
          regions.push(rect);
        }
      }
    });
    if (regions.length > MAX_REGIONS) {
      // Too many small targets: one box around them beats losing clicks.
      var left = Math.min.apply(null, regions.map(function (r) { return r[0]; }));
      var top = Math.min.apply(null, regions.map(function (r) { return r[1]; }));
      var right = Math.max.apply(null, regions.map(function (r) { return r[0] + r[2]; }));
      var bottom = Math.max.apply(null, regions.map(function (r) { return r[1] + r[3]; }));
      regions = [[left, top, right - left, bottom - top]];
    }
    return regions;
  }

  /** Milliseconds until `regions` is worth telling; 0 for now. */
  function regionsWait(regions) {
    var known = JSON.parse(lastRegions);
    var small =
      known.length === regions.length &&
      regions.every(function (region, i) {
        return region.every(function (side, j) {
          return Math.abs(side - known[i][j]) < REGION_STEP_PX;
        });
      });
    return small ? Math.max(0, REGION_PAUSE_MS - (performance.now() - regionsAt)) : 0;
  }

  function measure() {
    measureFrame = 0;
    if (!root) {
      return;
    }
    publishDemand();
    var regions = paused ? [] : collectRegions();
    var raw = JSON.stringify(regions);
    var wait = raw === lastRegions ? 0 : regionsWait(regions);
    if (wait > 0) {
      measureTimer = measureTimer || setTimeout(function () {
        measureTimer = 0;
        scheduleMeasure();
      }, wait);
    } else if (raw !== lastRegions) {
      regionsAt = performance.now();
      lastRegions = raw;
      post({ type: "regions", regions: regions });
    }
    askForFocus();
    // CSS motion moves elements without a DOM change, so follow it to its end.
    var moving =
      !paused &&
      regions.length > 0 &&
      typeof root.getAnimations === "function" &&
      root.getAnimations({ subtree: true }).some(function (animation) {
        return animation.playState === "running";
      });
    if (moving) {
      scheduleMeasure();
    }
  }

  function scheduleMeasure() {
    if (root && !measureFrame) {
      measureFrame = nextFrame(measure);
    }
  }

  /* ---- keyboard ---- */

  function overlayFocus() {
    var focused = document.activeElement;
    return root && focused && focused !== document.body && root.contains(focused) ? focused : null;
  }

  /** A plugin focused its own element while the native chat had the keyboard. The native
   * side grants it only right after something the user did. */
  function askForFocus() {
    var focused = overlayFocus();
    // While covered nothing is granted, so ask again afterwards.
    if (!focused || paused || document.hasFocus()) {
      askedFocusFor = null;
    } else if (askedFocusFor !== focused) {
      askedFocusFor = focused;
      post({ type: "wantKeyboard" });
    }
  }

  /** Clicking an overlay moves native keyboard focus into this page. When no element here
   * kept it, typing must go on in the composer. */
  function settleFocus() {
    setTimeout(function () {
      if (root && document.hasFocus() && !overlayFocus()) {
        post({ type: "releaseKeyboard" });
      }
    }, FOCUS_SETTLE_MS);
  }

  function listen() {
    var controller = new AbortController();
    var passive = { signal: controller.signal, passive: true };
    var capture = { signal: controller.signal, passive: true, capture: true };
    var on = function (target, names, fn, options) {
      names.forEach(function (name) {
        target.addEventListener(name, fn, options);
      });
    };
    on(window, ["resize"], scheduleMeasure, passive);
    on(root, ["scroll", "transitionrun", "transitionend", "animationstart", "animationend"], scheduleMeasure, capture);
    on(window, ["focus"], function () {
      post({ type: "keyboard", held: true });
      settleFocus();
    }, passive);
    on(window, ["blur"], function () {
      post({ type: "keyboard", held: false });
    }, passive);
    on(root, ["pointerup", "pointercancel", "focusout"], settleFocus, capture);
    // Pointer moves over a plugin's own controls reach this page instead of the chat.
    on(root, ["pointermove"], function (event) {
      var target = event.target instanceof Element ? event.target.closest('[data-wings-slot="' + AREA + '"]') : null;
      panes.forEach(function (pane) {
        if (pane.element === target) {
          var rect = target.getBoundingClientRect();
          queuePointer(pane, event.clientX - rect.left, event.clientY - rect.top);
        }
      });
    }, passive);
    // Runs after the plugin's own handlers, which may claim Escape for themselves.
    on(window, ["keydown"], function (event) {
      if (event.key === "Escape" && !event.defaultPrevented) {
        post({ type: "releaseKeyboard" });
      }
    }, passive);

    var mutations = new MutationObserver(scheduleMeasure);
    mutations.observe(root, {
      attributeFilter: ["class", "disabled", "hidden", "inert", "style"],
      attributes: true,
      childList: true,
      subtree: true
    });
    return function () {
      controller.abort();
      mutations.disconnect();
    };
  }

  /* ---- snapshots ---- */

  function place(pane, next) {
    var style = pane.element.style;
    style.left = next.left + "px";
    style.top = next.top + "px";
    style.width = next.width + "px";
    style.height = next.height + "px";
    if (next.sessionId === null) {
      pane.element.removeAttribute("data-session-id");
    } else {
      pane.element.setAttribute("data-session-id", next.sessionId);
    }
    var state = {
      busy: next.busy,
      focused: next.focused,
      landing: next.landing,
      sessionId: next.sessionId,
      width: next.width,
      height: next.height,
      composer: next.composer,
      scrolledUp: next.scrolledUp
    };
    var changed = JSON.stringify(state) !== JSON.stringify(pane.state);
    if (changed) {
      pane.state = state;
    }
    return changed;
  }

  function dropPane(pane) {
    cancelMove(pane);
    panes.delete(pane.id);
    pane.element.remove();
  }

  function notify() {
    Array.from(listeners).forEach(function (listener) {
      guarded(listener, api.panes());
    });
  }

  var api = {
    mount: function (element) {
      if (root === element) {
        return;
      }
      api.unmount();
      root = element;
      root.style.cssText = "position:fixed;inset:0;pointer-events:none";
      teardown = listen();
      lastDemand = "";
      lastRegions = "[]";
      post({ type: "mounted" });
    },
    update: function (snapshot) {
      if (!root || !snapshot || !Array.isArray(snapshot.panes)) {
        return;
      }
      paused = snapshot.paused === true;
      // Out of the viewport, not `display: none`: overlays see it through an
      // IntersectionObserver, and a paused game keeps its focus and its size.
      root.style.transform = paused ? "translateX(-200vw)" : "";
      var seen = new Set();
      var changed = false;
      snapshot.panes.forEach(function (next) {
        var pane = panes.get(next.id);
        if (!pane) {
          pane = createPane(next.id);
          panes.set(next.id, pane);
          root.appendChild(pane.element);
          changed = true;
        }
        seen.add(next.id);
        changed = place(pane, next) || changed;
      });
      Array.from(panes.values()).forEach(function (pane) {
        if (!seen.has(pane.id)) {
          dropPane(pane);
          changed = true;
        }
      });
      if (changed) {
        notify();
      }
      scheduleMeasure();
    },
    unmount: function () {
      if (!root) {
        return;
      }
      Array.from(panes.values()).forEach(dropPane);
      notify();
      clearTimeout(measureTimer);
      measureTimer = 0;
      if (measureFrame) {
        dropFrame(measureFrame);
        measureFrame = 0;
      }
      if (teardown) {
        teardown();
        teardown = null;
      }
      root = null;
      post({ type: "unmounted" });
    },
    /** Current panes: `{ id, element, state, createOwner(), reserve(px) }`. */
    panes: function () {
      return Array.from(panes.values());
    },
    /** Calls `listener(panes)` whenever a pane appears, changes or goes away. */
    subscribe: function (listener) {
      listeners.add(listener);
      return function () {
        listeners.delete(listener);
      };
    },
    /** Native input over the chat, never with typed text. */
    activity: function (id, activity) {
      var pane = panes.get(id);
      if (!pane) {
        return;
      }
      if (activity.type === "pointer") {
        queuePointer(pane, activity.x, activity.y);
        scheduleMeasure();
      } else if (activity.type === "press") {
        // A press on the native chat never reaches this page, so tell overlays that
        // close themselves on an outside press.
        var rect = pane.element.getBoundingClientRect();
        document.body.dispatchEvent(
          new PointerEvent("pointerdown", {
            bubbles: true,
            clientX: rect.left + activity.x,
            clientY: rect.top + activity.y,
            isPrimary: true,
            pointerType: "mouse"
          })
        );
      } else {
        if (activity.type === "leave") {
          cancelMove(pane);
        }
        emit(pane, { type: activity.type });
      }
    }
  };
  window.__wingsChatOverlay = api;
})();
