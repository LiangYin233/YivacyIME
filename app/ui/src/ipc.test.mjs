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
