import assert from "node:assert/strict";
import test from "node:test";
import { act } from "react";
import {
  clickElement,
  createDefaultCandidateUi,
  flushUi,
  installUiDom,
  loadUiModule,
  mountReact,
} from "../test-support.mjs";

const target = {
  candidate_id: 12,
  text: "你好",
  snapshot_revision: 4,
  actionable: true,
  user_entry: true,
  pinned: false,
  menu_id: 7,
};

const labels = (container) =>
  Array.from(container.querySelectorAll(".candidate-menu-item")).map((item) => item.textContent);

async function mountMenu() {
  const dom = installUiDom({
    invokeHandler: async (cmd) => (cmd === "candidate_get_preferences" ? {
      candidate_ui: createDefaultCandidateUi(),
      candidate_tags: { gram: true, user: true, onnx: true, correction: true },
    } : undefined),
  });
  const React = await import("react");
  const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
  const mounted = await mountReact(React.createElement(CandidateMenu));
  return { dom, mounted };
}

async function openMenu(dom, payload) {
  await act(async () => dom.bridge.emit("candidate-menu-open", payload));
  await flushUi();
}

test("native menu input acts only on the button pressed and released in the same opening", async () => {
  const { dom, mounted } = await mountMenu();
  try {
    const pointer = (kind) => act(async () => dom.bridge.emit("candidate-menu-pointer", { kind, x: 20, y: 12 }));
    dom.document.elementFromPoint = () => mounted.container.querySelector(".candidate-menu-item");
    await openMenu(dom, target);
    await pointer("down");
    await openMenu(dom, { ...target, menu_id: 8 });
    await pointer("up");
    await pointer("down");
    await pointer("up");
    await openMenu(dom, { ...target, menu_id: 9, actionable: false });
    await pointer("down");
    await pointer("up");
    const actions = dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "candidate_action");
    assert.deepEqual(actions.map(({ args }) => args), [{ candidateId: 12, snapshotRevision: 4, action: "block" }]);
  } finally {
    await mounted.unmount();
    await dom.cleanup();
  }
});

test("CandidateMenu reports readiness after installing its listener and forwards actions", async () => {
  const installed = Promise.withResolvers();
  let registered = () => {};
  const dom = installUiDom({
    invokeHandler: async (cmd) => (cmd === "candidate_get_preferences" ? {
      candidate_ui: createDefaultCandidateUi(),
      candidate_tags: { gram: true, user: true, onnx: true, correction: true },
    } : undefined),
  });
  const listen = dom.bridge.listen;
  dom.bridge.listen = (name, handler) => {
    registered = listen(name, handler);
    return installed.promise;
  };

  try {
    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));
    try {
      const readies = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_ready");
      const sizes = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_size");
      assert.equal(mounted.container.querySelector(".candidate-menu"), null);
      assert.equal(readies().length, 0, "readiness waits for the listener to install");

      await act(async () => installed.resolve(() => registered()));
      await flushUi();
      assert.equal(readies().length, 1);

      await openMenu(dom, target);
      assert.deepEqual(labels(mounted.container), ["屏蔽", "置顶", "用户词典次数 +1", "用户词典次数 −1", "删除该用户词"]);
      assert.equal(mounted.container.querySelector(".candidate-menu-title").textContent, "你好");
      assert.equal(mounted.container.querySelector(".candidate-menu").dataset.layout, "horizontal");
      assert.deepEqual(sizes().map((call) => call.args.menuId), [7]);

      await clickElement(mounted.container.querySelector(".candidate-menu-item"));
      const actions = dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_action");
      assert.deepEqual(actions[0].args, { candidateId: 12, snapshotRevision: 4, action: "block" });

      await openMenu(dom, { ...target, menu_id: 8, text: "世界" });
      assert.equal(mounted.container.querySelector(".candidate-menu-title").textContent, "世界");
      assert.deepEqual(sizes().map((call) => call.args.menuId), [7, 8]);
      assert.equal(readies().length, 1);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateMenu adapts actions to non-user, pinned, and non-actionable candidates", async () => {
  const { dom, mounted } = await mountMenu();
  try {
    const actions = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_action");

    await openMenu(dom, { ...target, user_entry: false });
    assert.deepEqual(labels(mounted.container), ["屏蔽", "置顶", "动态调频 +1", "动态调频 −1"]);
    const items = Array.from(mounted.container.querySelectorAll(".candidate-menu-item"));
    await clickElement(items[2]);
    await clickElement(items[3]);
    assert.deepEqual(actions().map((call) => call.args.action), [
      { adjust_count: { delta: 1 } },
      { adjust_count: { delta: -1 } },
    ]);

    await openMenu(dom, { ...target, pinned: true });
    const pin = mounted.container.querySelector('.candidate-menu-item[data-pinned="true"]');
    assert.equal(pin.textContent, "置顶✓");
    assert.equal(pin.getAttribute("aria-pressed"), "true");
    assert.equal(pin.title, "再次点击取消置顶");
    await clickElement(pin);
    assert.deepEqual(actions()[2].args.action, "pin");

    await openMenu(dom, { ...target, actionable: false });
    const disabled = Array.from(mounted.container.querySelectorAll(".candidate-menu-item"));
    assert.equal(disabled.length, 5);
    assert.ok(disabled.every((item) => item.disabled));
    await clickElement(disabled[1]);
    assert.equal(actions().length, 3);

    const cursors = () => dom.bridge.invokeCalls
      .filter((call) => call.cmd === "candidate_popup_cursor")
      .map((call) => call.args.pointer);
    dom.document.elementFromPoint = () => mounted.container.querySelector(".candidate-menu-item");
    await openMenu(dom, { ...target, menu_id: 10, actionable: true });
    await act(async () => dom.bridge.emit("candidate-menu-pointer", { kind: "move", x: 20, y: 12 }));
    await flushUi(2);
    assert.deepEqual(cursors(), [true]);

    await openMenu(dom, { ...target, menu_id: 11, actionable: false });
    await flushUi(2);
    assert.deepEqual(cursors(), [true, false]);
  } finally {
    await mounted.unmount();
    await dom.cleanup();
  }
});
