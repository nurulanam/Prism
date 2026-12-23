// The bridge between the webview and the Rust host.
// The host injects this file as an initialization script and answers
// messages with window.__RATTLEKIT__.resolve(id, ok, payload).
(function () {
  // Initialization scripts run in every frame, so a page the app embeds sees
  // this file too. The bridge belongs to the top-level app page only: the
  // host sets the page token in the top frame alone, and a subframe gets
  // nothing to call.
  if (window !== window.top) return;
  var pending = new Map();
  var listeners = new Map();
  // Monotonic from a random start, so ids do not repeat across page loads.
  var nextId = crypto.getRandomValues(new Uint32Array(1))[0];

  function newId() {
    // Numeric id, matching the host's {id: u32, command, payload} envelope.
    // A counter never reuses a live id (a random one could overwrite a
    // pending entry and hang its promise); skipping pending covers wrap.
    do {
      nextId = (nextId + 1) >>> 0;
    } while (pending.has(nextId));
    return nextId;
  }

  window.__RATTLEKIT__ = {
    resolve: function (id, ok, payload) {
      var entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) entry.resolve(payload);
      else entry.reject(payload);
    },
    emit: function (name, payload) {
      var subs = listeners.get(name);
      if (subs) subs.forEach(function (cb) {
        try {
          cb(payload);
        } catch (e) {
          // Rethrow asynchronously so one listener's throw does not abort the rest.
          setTimeout(function () { throw e; }, 0);
        }
      });
    }
  };

  // The host injects a script before this one setting the window's label and
  // the page token; both are absent when that script is not (an older host).
  var windowLabel =
    (window.__RATTLEKIT_WINDOW__ && window.__RATTLEKIT_WINDOW__.label) || null;
  var pageToken = window.__RATTLEKIT_TOKEN__ || null;
  // Keep the token out of reach of page script; the local copy is what invoke
  // reads. A non-configurable property cannot be deleted, hence the try.
  try {
    delete window.__RATTLEKIT_TOKEN__;
  } catch (e) {}

  window.rattlekit = {
    windowLabel: windowLabel,
    invoke: function (command, payload, options) {
      // Only a finite, non-negative number is a timeout; anything else keeps
      // the default, so a typo cannot silently disable it (0 opts out).
      var timeoutMs = options && typeof options.timeoutMs === "number" &&
          isFinite(options.timeoutMs) && options.timeoutMs >= 0 ? options.timeoutMs : 30000;
      return new Promise(function (resolve, reject) {
        var id = newId();
        var timer = null;
        // Clear the timer and the pending entry on either outcome.
        function settle(fn, value) {
          if (timer !== null) clearTimeout(timer);
          pending.delete(id);
          fn(value);
        }
        pending.set(id, {
          resolve: function (value) { settle(resolve, value); },
          reject: function (error) { settle(reject, error); }
        });
        if (timeoutMs > 0) {
          timer = setTimeout(function () {
            if (!pending.has(id)) return;
            settle(reject, { error: "invoke timed out", code: "timeout", command: command });
          }, timeoutMs);
        }
        try {
          // Token first: the host scans the envelope's keys in order to find
          // it, so a payload after it is never walked.
          var envelope = { id: id };
          // Only when the host injected one: an older host has no token.
          if (pageToken !== null) envelope.token = pageToken;
          envelope.command = command;
          envelope.payload = payload === undefined ? null : payload;
          var message = JSON.stringify(envelope);
          window.ipc.postMessage(message);
        } catch (e) {
          // A circular value, BigInt or a throwing postMessage: settle now,
          // or the entry and its timer would stay pending until the timeout.
          settle(reject, { error: "payload could not be sent", code: "bad payload", command: command });
        }
      });
    },
    listen: function (name, cb) {
      var subs = listeners.get(name) || new Set();
      subs.add(cb);
      listeners.set(name, subs);
      return function () { subs.delete(cb); };
    }
  };
})();
