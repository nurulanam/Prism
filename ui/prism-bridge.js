// The prism:// page bridge — the same envelope as RattleKit's own bridge
// ({id, command, payload} in, resolve(id, ok, payload) out), gated by the
// per-webview token the prism:// protocol handler injects into our pages.
// Fetched web content never sees the token, so it can only send payloads
// that the host rejects.
(function () {
  if (window.__PRISM__) return; // idempotent: init script + <script src>
  var seq = Math.floor(Math.random() * 1e6) + 1;
  var pending = new Map();
  var listeners = new Map();
  var MODE_MOCK = null;

  function token() {
    return window.__PRISM_TOKEN__ || null;
  }

  function post(message) {
    if (!window.ipc || !window.ipc.postMessage) return false;
    window.ipc.postMessage(JSON.stringify(message));
    return true;
  }

  function invoke(cmd, payload) {
    if (isMock()) return mockInvoke(cmd, payload);
    return new Promise(function (resolve, reject) {
      var id = seq++;
      pending.set(id, { resolve: resolve, reject: reject });
      var sent = post({ id: id, t: token(), cmd: cmd, payload: payload });
      if (!sent) {
        pending.delete(id);
        reject(new Error("bridge unavailable outside Prism"));
        return;
      }
      setTimeout(function () {
        if (pending.has(id)) {
          pending.delete(id);
          reject(new Error(cmd + ": timed out"));
        }
      }, 10000);
    });
  }

  // One-way message (no response expected).
  function send(cmd, payload) {
    if (isMock()) return;
    post({ t: token(), cmd: cmd, payload: payload });
  }

  function resolve(id, ok, payloadJson) {
    var entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    var value = null;
    try { value = JSON.parse(payloadJson); } catch (e) { /* keep null */ }
    if (ok) entry.resolve(value);
    else entry.reject(new Error((value && value.error) || "command failed"));
  }

  function listen(name, cb) {
    if (!listeners.has(name)) listeners.set(name, []);
    listeners.get(name).push(cb);
    return function () {
      var list = listeners.get(name) || [];
      var at = list.indexOf(cb);
      if (at >= 0) list.splice(at, 1);
    };
  }

  function emit(name, payloadJson) {
    var value = null;
    try { value = JSON.parse(payloadJson); } catch (e) { /* keep null */ }
    (listeners.get(name) || []).forEach(function (cb) {
      try { cb(value); } catch (e) { /* listener error is its own */ }
    });
  }

  // Called by the host right after the lock engages.
  function onLock(reasonJson) {
    emit("prism:lock", reasonJson === true ? "true" : String(reasonJson));
    if (window.__PRISM_ON_LOCK__) window.__PRISM_ON_LOCK__(reasonJson);
  }

  function isMock() {
    if (MODE_MOCK !== null) return MODE_MOCK;
    // No ipc channel and no rattlekit bridge: we are being previewed
    // statically (design preview), not running inside Prism.
    MODE_MOCK = !window.ipc && !window.rattlekit;
    return MODE_MOCK;
  }

  // ---- preview mock -----------------------------------------------------
  function mockInvoke(cmd, payload) {
    payload = payload || {};
    return Promise.resolve({ mock: true, cmd: cmd, payload: payload, note: "design preview" });
  }

  window.__PRISM__ = {
    invoke: invoke,
    send: send,
    resolve: resolve,
    listen: listen,
    emit: emit,
    onLock: onLock,
  };
})();
