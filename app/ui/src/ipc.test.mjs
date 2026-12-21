import assert from "node:assert/strict";
import test from "node:test";
import { flushUi, installUiDom, loadUiModule } from "./test-support.mjs";

test("subscribeEvent disposes late registrations, gates delivery, and reports setup failures", async () => {
  let dom = installUiDom();
  try {
    let settleRegistration;
    let disposals = 0;
    dom.bridge.listen = () => new Promise((resolve) => {
      settleRegistration = () => resolve(() => { disposals += 1; });
    });
    const { subscribeEvent } = await loadUiModule("src/ipc.ts");
    let ready = 0;
    const seen = [];
    const unsubscribe = subscribeEvent("settings-navigate", (payload) => seen.push(payload), {
      onReady: () => { ready += 1; },
    });
    unsubscribe();
    settleRegistration();
    await flushUi(2);
    assert.deepEqual({ ready, disposals, seen }, { ready: 0, disposals: 1, seen: [] });
  } finally {
    await dom.cleanup();
  }

  dom = installUiDom();
  try {
    let handler;
    let unlistenCalls = 0;
    dom.bridge.listen = (_name, nextHandler) => {
      handler = nextHandler;
      return Promise.resolve(() => { unlistenCalls += 1; });
    };
    const { subscribeEvent } = await loadUiModule("src/ipc.ts");
    const seen = [];
    let ready = 0;
    const unsubscribe = subscribeEvent("settings-navigate", (payload) => seen.push(payload), {
      onReady: () => { ready += 1; },
    });
    await flushUi(2);
    handler({ payload: 1 });
    unsubscribe();
    handler({ payload: 2 });
    assert.deepEqual({ ready, unlistenCalls, seen }, { ready: 1, unlistenCalls: 1, seen: [1] });
  } finally {
    await dom.cleanup();
  }

  dom = installUiDom();
  try {
    const failure = new Error("listen failed");
    dom.bridge.listen = () => Promise.reject(failure);
    const { subscribeEvent } = await loadUiModule("src/ipc.ts");
    const errors = [];
    subscribeEvent("settings-navigate", () => {}, { onError: (error) => errors.push(error) });
    await flushUi(2);
    assert.deepEqual(errors, [failure]);
  } finally {
    await dom.cleanup();
  }
});

test("closing settings waits for outstanding requests including failures", async () => {
  let complete;
  let fail;
  const dom = installUiDom({
    invokeHandler: (cmd) => new Promise((resolve, reject) => {
      if (cmd === "settings_update") complete = resolve;
      else fail = reject;
    }),
  });
  try {
    const { finishSettingsRequests, invokeSettings } = await loadUiModule("src/ipc.ts");
    const save = invokeSettings("settings_update", {});
    const restart = invokeSettings("settings_restart_engine", undefined);
    let closed = false;
    const close = finishSettingsRequests().then(() => { closed = true; });
    fail(new Error("offline"));
    await restart;
    await flushUi(1);
    assert.equal(closed, false);
    complete({});
    await Promise.all([save, close]);
    assert.equal(closed, true);
  } finally {
    await dom.cleanup();
  }
});
