(function () {
  var REAL = !!(window.rattlekit && window.rattlekit.invoke);
  if (!REAL) document.body.classList.add("mock");

  // ---- transport --------------------------------------------------------
  function invoke(cmd, payload) {
    // The host registers exactly ONE #[command] — prism_invoke(cmd, payload)
    // — which fans out to the shared dispatcher. RattleKit maps the invoke
    // payload's fields onto the command's arguments (one field per
    // argument), so the envelope must carry {cmd, payload}: passing the
    // dispatcher key ("browser.init") as the command name fails with
    // "unknown command" on every call (D-008).
    if (REAL) {
      var call = window.rattlekit.invoke(
        "prism_invoke",
        { cmd: cmd, payload: payload === undefined ? null : payload },
        { timeoutMs: 8000 }
      );
      // Failures are visible IN the UI (a dead click must never be silent)
      // and on the console; the rejection still reaches the caller.
      call["catch"](function (error) {
        var msg = (error && error.error) || String(error);
        console.error("prism: " + cmd + " failed:", error);
        toast("\u26a0 " + cmd + ": " + msg);
      });
      return call;
    }
    return mockInvoke(cmd, payload);
  }
  function listen(name, cb) {
    if (REAL && window.rattlekit.listen) return window.rattlekit.listen(name, cb);
    return mockListen(name, cb);
  }

  // ---- state ------------------------------------------------------------
  var tabs = [];          // [{id, url, title, pinned, group}]
  var active = null;
  var shieldTotal = 0;
  var shieldOn = true;

  var el = function (id) { return document.getElementById(id); };
  var tabsEl = el("tabs"), omnibox = el("omnibox"), preview = el("preview-content");

  function toast(message, ms) {
    var t = el("toast");
    t.textContent = message;
    t.style.display = "block";
    clearTimeout(toast._t);
    toast._t = setTimeout(function () { t.style.display = "none"; }, ms || 2600);
  }

  function renderTabs() {
    tabsEl.innerHTML = "";
    tabs.forEach(function (tab) {
      var node = document.createElement("div");
      node.className = "tab" + (tab.id === active ? " active" : "") + (tab.pinned ? " pinned" : "");
      node.setAttribute("role", "tab");
      node.setAttribute("aria-selected", tab.id === active ? "true" : "false");
      var dot = document.createElement("span");
      dot.className = "dot";
      var title = document.createElement("span");
      title.className = "title";
      title.textContent = tab.title || prettyUrl(tab.url);
      title.title = tab.url;
      var close = document.createElement("button");
      close.className = "close";
      close.textContent = "\u00d7";
      close.title = "Close tab";
      close.setAttribute("aria-label", "Close " + (tab.title || "tab"));
      close.addEventListener("click", function (e) {
        e.stopPropagation();
        invoke("tabs.close", { id: tab.id });
      });
      node.appendChild(dot);
      node.appendChild(title);
      node.appendChild(close);
      node.addEventListener("click", function () { invoke("tabs.activate", { id: tab.id }); });
      tabsEl.appendChild(node);
    });
    var activeTab = tabs.filter(function (t) { return t.id === active; })[0];
    if (activeTab) {
      omnibox.value = activeTab.url === "prism://localhost/newtab" ? "" : activeTab.url;
      setNav(activeTab);
      setPreview(activeTab);
    }
  }

  function setNav(tab) {
    el("back").classList.toggle("enabled", (tab.visits || 0) > 1);
    el("forward").classList.toggle("enabled", false);
  }

  function prettyUrl(url) {
    if (!url) return "New tab";
    if (url.indexOf("prism://localhost/newtab") === 0) return "New tab";
    if (url.indexOf("prism://localhost/settings") === 0) return "Settings";
    if (url.indexOf("prism://localhost/shield") === 0) return "Shield dashboard";
    return url.replace(/^https?:\/\//, "").split("/")[0] || url;
  }

  function previewUrlFor(tab) {
    if (!tab) return "newtab.html";
    if (tab.url.indexOf("prism://localhost/newtab") === 0) return "newtab.html";
    if (tab.url.indexOf("prism://localhost/settings") === 0) return "settings.html";
    if (tab.url.indexOf("prism://localhost/shield") === 0) return "shield.html";
    return "preview-page.html";
  }

  function setPreview(tab) {
    if (!document.body.classList.contains("mock")) return;
    preview.src = previewUrlFor(tab);
  }

  // ---- commands ---------------------------------------------------------
  el("newtab-btn").addEventListener("click", function () { invoke("tabs.new", {}); });
  el("back").addEventListener("click", function () { invoke("nav.back", {}); });
  el("forward").addEventListener("click", function () { invoke("nav.forward", {}); });
  el("reload").addEventListener("click", function () { invoke("nav.reload", {}); });
  el("lock-btn").addEventListener("click", function () { invoke("lock.now", {}); });
  el("shield-chip").addEventListener("click", function () {
    invoke("ui.open-page", { page: "shield" });
  });
  el("menu-btn").addEventListener("click", function () {
    invoke("ui.open-page", { page: "settings" });
  });
  omnibox.addEventListener("keydown", function (e) {
    if (e.key !== "Enter") return;
    var value = omnibox.value.trim();
    if (!value) return;
    invoke("nav.url", { url: value });
    omnibox.blur();
  });

  document.addEventListener("keydown", function (e) {
    // Chrome-focused shortcuts. Shortcuts while a page has focus belong to
    // the page (known MVP limitation, see docs).
    var mod = e.ctrlKey || e.metaKey;
    if (mod && e.shiftKey && (e.key === "L" || e.key === "l")) { e.preventDefault(); invoke("lock.now", {}); }
    else if (mod && (e.key === "T" || e.key === "t")) { e.preventDefault(); invoke("tabs.new", {}); }
    else if (mod && (e.key === "W" || e.key === "w")) { e.preventDefault(); if (active) invoke("tabs.close", { id: active }); }
    else if (mod && (e.key === "R" || e.key === "r")) { e.preventDefault(); invoke("nav.reload", {}); }
    else if (mod && (e.key === "L" || e.key === "l")) { e.preventDefault(); omnibox.select(); }
  });

  // ---- events -----------------------------------------------------------
  listen("prism:tabs", function (payload) {
    if (!payload) return;
    tabs = (payload.tabs || []).map(function (t) { return t; });
    active = payload.active;
    renderTabs();
  });
  listen("prism:nav", function (payload) {
    if (!payload) return;
    tabs.forEach(function (tab) {
      if (tab.id === payload.id) {
        tab.url = payload.url;
        if (tab.id === active) {
          omnibox.value = payload.url.indexOf("prism://localhost/newtab") === 0 ? "" : payload.url;
          setPreview(tab);
        }
      }
    });
    renderTabs();
  });
  listen("prism:shield", function (payload) {
    if (!payload) return;
    shieldTotal = payload.total || shieldTotal + 1;
    el("shield-count").textContent = shieldTotal > 0 ? shieldTotal + " blocked" : "Shield";
  });
  listen("prism:lock", function (payload) {
    // In the real app the lock overlay is a separate webview; the chrome
    // just dims. In the preview, show the lock page fullscreen.
    var locked = payload && payload.locked;
    if (locked) {
      preview.src = "lock.html";
    } else {
      var tab = tabs.filter(function (t) { return t.id === active; })[0];
      setPreview(tab);
    }
  });
  listen("prism:newwindow", function (payload) {
    if (payload && payload.url) invoke("tabs.new", { url: payload.url });
  });
  listen("prism:lock-failure", function (payload) {
    toast((payload && payload.message) || "Wrong PIN.");
  });

  function applySnapshot(snapshot) {
    if (!snapshot) return;
    tabs = (snapshot.tabs && snapshot.tabs.tabs) || [];
    active = snapshot.tabs && snapshot.tabs.active;
    shieldOn = snapshot.shield && snapshot.shield.enabled;
    shieldTotal = (snapshot.shield && snapshot.shield.stats && snapshot.shield.stats.total_blocked) || 0;
    var chip = el("shield-chip");
    chip.classList.toggle("ok", shieldOn);
    chip.classList.toggle("off", !shieldOn);
    chip.title = shieldOn ? "Prism Shield: blocking trackers" : "Prism Shield: off";
    el("shield-count").textContent = shieldTotal > 0 ? shieldTotal + " blocked" : "Shield";
    renderTabs();
  }

  // ---- boot -------------------------------------------------------------
  // Bridge status is shown ON SCREEN: a dead-looking window must say whether
  // it is mocking (no host bridge) or connected, and boot failures surface
  // as toasts via the invoke wrapper above.
  if (REAL) {
    toast("[prism] bridge: connected");
  } else {
    toast("[prism] bridge: MOCK \u2014 no host bridge found", 6000);
    console.error("prism: no window.rattlekit bridge \u2014 running in mock mode");
  }
  invoke("state.sync", {}).then(applySnapshot).catch(function (error) {
    console.error("prism: state.sync failed:", error);
  });
  invoke("browser.init", {}).then(applySnapshot).catch(function (error) {
    console.error("prism: browser.init failed:", error);
  });

  // ---- preview mock -----------------------------------------------------
  var mockId = 100;
  function mockInvoke(cmd, payload) {
    payload = payload || {};
    switch (cmd) {
      case "browser.init":
      case "state.sync":
        return Promise.resolve({
          tabs: { tabs: tabs, active: active },
          shield: { enabled: true, https_only: true, stats: { total_blocked: 47 } },
          lock: { locked: false, pin_set: true },
        });
      case "tabs.new": {
        var id = ++mockId;
        tabs.push({ id: id, url: "prism://localhost/newtab", title: "", pinned: false });
        active = id;
        renderTabs();
        return Promise.resolve({ id: id });
      }
      case "tabs.close": {
        var at = tabs.findIndex(function (t) { return t.id === payload.id; });
        if (at >= 0) tabs.splice(at, 1);
        if (active === payload.id) active = tabs.length ? tabs[tabs.length - 1].id : null;
        renderTabs();
        return Promise.resolve({});
      }
      case "tabs.activate":
        active = payload.id;
        renderTabs();
        return Promise.resolve({});
      case "tabs.pin": {
        var tab = tabs.filter(function (t) { return t.id === payload.id; })[0];
        if (tab) tab.pinned = payload.pinned !== false;
        renderTabs();
        return Promise.resolve({});
      }
      case "nav.url": {
        var atab = tabs.filter(function (t) { return t.id === active; })[0];
        if (atab) {
          atab.url = payload.url;
          atab.title = prettyUrl(payload.url);
          renderTabs();
        }
        return Promise.resolve({});
      }
      case "nav.reload":
      case "nav.back":
      case "nav.forward":
        return Promise.resolve({});
      case "lock.now":
        listen._emit("prism:lock", { locked: true, message: "Locked by you." });
        return Promise.resolve({});
      case "ui.open-page": {
        var nid = ++mockId;
        tabs.push({ id: nid, url: "prism://localhost/" + payload.page, title: "", pinned: false });
        active = nid;
        renderTabs();
        return Promise.resolve({});
      }
      default:
        return Promise.resolve({ note: "mock" });
    }
  }
  var mockListeners = {};
  mockListen = function (name, cb) {
    (mockListeners[name] = mockListeners[name] || []).push(cb);
    return function () {};
  };
  listen._emit = function (name, payload) {
    (mockListeners[name] || []).forEach(function (cb) { cb(payload); });
  };
})();
