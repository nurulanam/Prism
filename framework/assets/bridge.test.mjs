// Behavioral tests for bridge.js, run with Node's built-in test runner:
//   node --test assets/bridge.test.mjs
// bridge.js is an initialization script, so each test loads it fresh into a
// minimal fake window and drives it the way the host does.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { webcrypto } from "node:crypto";

const source = readFileSync(new URL("./bridge.js", import.meta.url), "utf8");

function load({ label, token, captureTimers, frame = false } = {}) {
  const sent = [];
  const scheduled = [];
  const window = {
    ipc: { postMessage: (message) => sent.push(JSON.parse(message)) },
    __RATTLEKIT_WINDOW__: label === undefined ? undefined : { label },
    __RATTLEKIT_TOKEN__: token,
  };
  window.top = frame ? {} : window;
  const setTimeout = captureTimers
    ? (fn) => scheduled.push(fn)
    : (fn, ms) => globalThis.setTimeout(fn, ms);
  new Function("window", "crypto", "setTimeout", source)(
    window,
    globalThis.crypto ?? webcrypto,
    setTimeout,
  );
  return { window, rattlekit: window.rattlekit, host: window.__RATTLEKIT__, sent, scheduled };
}

test("a subframe gets no bridge", () => {
  // Initialization scripts run in subframes too; the embedded frame must not
  // receive a callable bridge.
  const sub = load({ frame: true, label: "main" });
  assert.equal(sub.window.rattlekit, undefined);
  assert.equal(sub.window.__RATTLEKIT__, undefined);
  assert.equal(sub.sent.length, 0);
});

test("invoke posts the envelope and resolves on the host reply", async () => {
  const { rattlekit, host, sent } = load();
  const reply = rattlekit.invoke("greet", { name: "Ada" });
  assert.equal(sent.length, 1);
  assert.deepEqual(sent[0], { id: sent[0].id, command: "greet", payload: { name: "Ada" } });
  host.resolve(sent[0].id, true, { hello: "Ada" });
  assert.deepEqual(await reply, { hello: "Ada" });
});

test("an undefined payload is sent as null", async () => {
  const { rattlekit, host, sent } = load();
  const reply = rattlekit.invoke("ping");
  assert.equal(sent[0].payload, null);
  host.resolve(sent[0].id, true, null);
  await reply;
});

test("a failed reply rejects the promise", async () => {
  const { rattlekit, host, sent } = load();
  const reply = rattlekit.invoke("boom", null);
  host.resolve(sent[0].id, false, { error: "nope", code: "app" });
  await assert.rejects(reply, (error) => error.code === "app");
});

test("a reply for an unknown id is ignored", async () => {
  const { rattlekit, host, sent } = load();
  const reply = rattlekit.invoke("greet", null);
  host.resolve(sent[0].id + 1000, true, "wrong");
  host.resolve(sent[0].id, true, "right");
  assert.equal(await reply, "right");
});

test("invoke times out and rejects with code timeout", async () => {
  const { rattlekit, host, sent } = load();
  const reply = rattlekit.invoke("slow", null, { timeoutMs: 20 });
  await assert.rejects(reply, (error) => error.code === "timeout" && error.command === "slow");
  // A late reply after the timeout finds no pending entry and is dropped.
  host.resolve(sent[0].id, true, "late");
});

test("timeoutMs 0 disables the timeout", async () => {
  const { rattlekit, host, sent } = load();
  const reply = rattlekit.invoke("slow", null, { timeoutMs: 0 });
  await new Promise((resolve) => setTimeout(resolve, 40));
  host.resolve(sent[0].id, true, "eventually");
  assert.equal(await reply, "eventually");
});

test("an invalid timeoutMs keeps the default instead of disabling it", async () => {
  for (const timeoutMs of [NaN, -5, "soon", null]) {
    const { rattlekit, host, sent, scheduled } = load({ captureTimers: true });
    const reply = rattlekit.invoke("slow", null, { timeoutMs });
    // The default is armed: with the bug the timer was silently skipped.
    assert.equal(scheduled.length, 1, String(timeoutMs));
    host.resolve(sent[0].id, true, "answered");
    assert.equal(await reply, "answered", String(timeoutMs));
  }
  const { rattlekit, host, sent, scheduled } = load({ captureTimers: true });
  const reply = rattlekit.invoke("slow", null, { timeoutMs: 0 });
  assert.equal(scheduled.length, 0, "0 opts out");
  host.resolve(sent[0].id, true, "answered");
  await reply;
});

test("an unserializable payload rejects without posting", async () => {
  const { rattlekit, sent } = load();
  const circular = {};
  circular.self = circular;
  await assert.rejects(rattlekit.invoke("bad", circular), (error) => error.code === "bad payload");
  assert.equal(sent.length, 0);
});

test("a throwing postMessage rejects instead of leaving the promise pending", async () => {
  const { rattlekit, window } = load();
  window.ipc.postMessage = () => {
    throw new Error("ipc gone");
  };
  await assert.rejects(rattlekit.invoke("greet", {}), (error) => error.code === "bad payload");
});

test("ids are not reused while pending", async () => {
  const { rattlekit, host, sent } = load();
  const first = rattlekit.invoke("a", null);
  const second = rattlekit.invoke("b", null);
  assert.notEqual(sent[0].id, sent[1].id);
  host.resolve(sent[0].id, true, null);
  host.resolve(sent[1].id, true, null);
  await Promise.all([first, second]);
});

test("listen delivers events and the returned function unsubscribes", () => {
  const { rattlekit, host } = load();
  const seen = [];
  const off = rattlekit.listen("tick", (payload) => seen.push(payload));
  host.emit("tick", 1);
  off();
  host.emit("tick", 2);
  assert.deepEqual(seen, [1]);
});

test("a throwing listener does not stop the others", () => {
  const { rattlekit, host, scheduled } = load({ captureTimers: true });
  const seen = [];
  rattlekit.listen("tick", () => { throw new Error("boom"); });
  rattlekit.listen("tick", (payload) => seen.push(payload));
  host.emit("tick", 7);
  assert.deepEqual(seen, [7]);
  // The throw is deferred, not swallowed: one rethrow was scheduled.
  assert.equal(scheduled.length, 1);
  assert.throws(() => scheduled[0](), /boom/);
});

test("windowLabel comes from the injected script, or null without it", () => {
  assert.equal(load({ label: "settings" }).rattlekit.windowLabel, "settings");
  assert.equal(load().rattlekit.windowLabel, null);
});

test("the page token is sent when the host injected one, and omitted without it", async () => {
  const withToken = load({ token: "abc123" });
  const reply = withToken.rattlekit.invoke("greet", null);
  assert.equal(withToken.sent[0].token, "abc123");
  withToken.host.resolve(withToken.sent[0].id, true, null);
  await reply;

  const withoutToken = load();
  const bare = withoutToken.rattlekit.invoke("greet", null);
  assert.equal("token" in withoutToken.sent[0], false);
  withoutToken.host.resolve(withoutToken.sent[0].id, true, null);
  await bare;
});

test("the envelope carries the token before the payload", async () => {
  // The host scans the envelope's keys in order for the token, so a payload
  // after it is never walked.
  const { rattlekit, host, sent } = load({ token: "abc123" });
  const reply = rattlekit.invoke("greet", { big: "payload" });
  assert.deepEqual(Object.keys(sent[0]), ["id", "token", "command", "payload"]);
  host.resolve(sent[0].id, true, null);
  await reply;
});

test("the injected token global is deleted once the bridge has read it", async () => {
  const { window, rattlekit, host, sent } = load({ token: "abc123" });
  assert.equal("__RATTLEKIT_TOKEN__" in window, false);
  const reply = rattlekit.invoke("greet", null);
  assert.equal(sent[0].token, "abc123");
  host.resolve(sent[0].id, true, null);
  await reply;
});
