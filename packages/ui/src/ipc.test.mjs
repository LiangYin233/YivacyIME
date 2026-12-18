import assert from "node:assert/strict";
import test from "node:test";
import { flushUi, installUiDom, loadUiModule } from "./test-support.mjs";

test("subscribeEvent releases a registration that resolves after unsubscribe", async () => {
  const dom = installUiDom();
  try {
    let resolveRegistration;
    let disposeCalls = 0;
    dom.bridge.listen = () => new Promise((resolve) => {
      resolveRegistration = () => resolve(() => { disposeCalls += 1; });
    });
    const { subscribeEvent } = await loadUiModule("src/ipc.ts");
    let ready = 0;
    const seen = [];
    const unsubscribe = subscribeEvent("test-event", (payload) => seen.push(payload), {
      onReady: () => { ready += 1; },
    });
    unsubscribe();
    resolveRegistration();
    await flushUi(2);
    assert.equal(ready, 0);
    assert.equal(disposeCalls, 1);
    assert.deepEqual(seen, []);
  } finally {
    await dom.cleanup();
  }
});

test("subscribeEvent delivers events only while subscribed", async () => {
  const dom = installUiDom();
  try {
    let unlistenCalls = 0;
    let handler;
    dom.bridge.listen = (_name, nextHandler) => {
      handler = nextHandler;
      return Promise.resolve(() => { unlistenCalls += 1; });
    };
    const { subscribeEvent } = await loadUiModule("src/ipc.ts");
    const seen = [];
    let ready = 0;
    const unsubscribe = subscribeEvent("test-event", (payload) => seen.push(payload), {
      onReady: () => { ready += 1; },
    });
    await flushUi(2);
    assert.equal(ready, 1);
    handler({ payload: 1 });
    assert.deepEqual(seen, [1]);
    unsubscribe();
    assert.equal(unlistenCalls, 1);
    handler({ payload: 2 });
    assert.deepEqual(seen, [1], "a queued callback cannot deliver after unsubscribe");
  } finally {
    await dom.cleanup();
  }
});

test("subscribeEvent reports a registration failure through onError", async () => {
  const dom = installUiDom();
  try {
    const failure = new Error("listen failed");
    dom.bridge.listen = () => Promise.reject(failure);
    const { subscribeEvent } = await loadUiModule("src/ipc.ts");
    const errors = [];
    subscribeEvent("test-event", () => {}, { onError: (error) => errors.push(error) });
    await flushUi(2);
    assert.deepEqual(errors, [failure]);
  } finally {
    await dom.cleanup();
  }
});
