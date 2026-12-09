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

test("CandidateMenu renders the opened target and forwards the chosen action", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return createDefaultCandidateUi();
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));

    try {
      assert.equal(mounted.container.querySelector(".candidate-menu"), null);

      // Readiness is the contract that makes the native side deliver at all.
      const readies = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_ready");
      assert.equal(readies().length, 1, "the page reports its listener once it is registered");
      assert.equal(
        dom.bridge.invokeCalls.some((call) => call.cmd === "candidate_menu_size"),
        false,
        "nothing is measured before a target arrives",
      );

      await act(async () => {
        dom.bridge.emit("candidate-menu-open", target);
      });
      await flushUi(3);

      const items = Array.from(mounted.container.querySelectorAll(".candidate-menu-item"));
      assert.deepEqual(labels(mounted.container), ["屏蔽", "置顶", "用户词典次数 +1", "用户词典次数 −1", "删除该用户词"]);
      assert.equal(mounted.container.querySelector(".candidate-menu-title").textContent, "你好");
      assert.equal(mounted.container.querySelector(".candidate-menu").dataset.layout, "horizontal");
      assert.ok(items.every((item) => item.disabled === false));

      // The native side places the window from the measured size of this menu.
      const sizes = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_size");
      assert.equal(sizes().length, 1);
      assert.equal(sizes()[0].args.menuId, 7);

      await clickElement(items[0]);
      const actions = dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_action");
      assert.equal(actions.length, 1);
      assert.deepEqual(actions[0].args, { candidateId: 12, snapshotRevision: 4, action: "block" });

      // A newer opening replaces the target and is measured under its own id,
      // so the previous opening's size can no longer place the window.
      await act(async () => {
        dom.bridge.emit("candidate-menu-open", { ...target, menu_id: 8, text: "世界" });
      });
      await flushUi(3);
      assert.equal(mounted.container.querySelector(".candidate-menu-title").textContent, "世界");
      assert.deepEqual(sizes().map((call) => call.args.menuId), [7, 8]);
      assert.equal(readies().length, 1, "re-rendering an opening never repeats the readiness");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateMenu reports readiness only after its listener is installed", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return createDefaultCandidateUi();
      return undefined;
    },
  });

  try {
    // Hold the registration promise open, so mounting finishes before the
    // listener counts as installed.
    const installed = Promise.withResolvers();
    let registered = () => {};
    const listen = dom.bridge.listen;
    dom.bridge.listen = (eventName, handler) => {
      registered = listen(eventName, handler);
      return installed.promise;
    };

    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));

    try {
      const readies = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_ready");
      assert.equal(readies().length, 0, "readiness waits for the installed listener");

      await act(async () => {
        installed.resolve(() => registered());
      });
      await flushUi(3);
      assert.equal(readies().length, 1, "the installed listener reports readiness once");

      // Only after that readiness does an opening reach this page.
      await act(async () => {
        dom.bridge.emit("candidate-menu-open", target);
      });
      await flushUi(3);
      const sizes = dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_size");
      assert.deepEqual(sizes.map((call) => call.args.menuId), [7]);
      assert.equal(readies().length, 1);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateMenu hides the user entry action for candidates that are not user words", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return createDefaultCandidateUi();
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-menu-open", { ...target, user_entry: false });
      });
      await flushUi(3);

      assert.deepEqual(labels(mounted.container), ["屏蔽", "置顶", "动态调频 +1", "动态调频 −1"]);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateMenu adjusts the count of the layer the candidate belongs to", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return createDefaultCandidateUi();
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-menu-open", { ...target, user_entry: false });
      });
      await flushUi(3);

      const items = Array.from(mounted.container.querySelectorAll(".candidate-menu-item"));
      await clickElement(items[2]);
      await clickElement(items[3]);
      const actions = dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_action");
      assert.deepEqual(actions[0].args, {
        candidateId: 12,
        snapshotRevision: 4,
        action: { adjust_count: { delta: 1 } },
      });
      assert.deepEqual(actions[1].args.action, { adjust_count: { delta: -1 } });
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateMenu marks the pin action of an already pinned candidate", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return createDefaultCandidateUi();
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-menu-open", { ...target, pinned: true });
      });
      await flushUi(3);

      const pin = mounted.container.querySelector('.candidate-menu-item[data-pinned="true"]');
      assert.ok(pin, "only the pin action carries the pinned mark");
      assert.equal(pin.textContent, "置顶✓");
      assert.equal(pin.getAttribute("aria-pressed"), "true");
      assert.equal(pin.title, "再次点击取消置顶");

      // The same action toggles the pin off, so it must state the pin action.
      await clickElement(pin);
      const actions = dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_action");
      assert.deepEqual(actions[0].args.action, "pin");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateMenu disables every action for a candidate the engine cannot act on", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return createDefaultCandidateUi();
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const { CandidateMenu } = await loadUiModule("src/candidate/CandidateMenu.tsx");
    const mounted = await mountReact(React.createElement(CandidateMenu));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-menu-open", { ...target, actionable: false });
      });
      await flushUi(3);

      const items = Array.from(mounted.container.querySelectorAll(".candidate-menu-item"));
      assert.equal(items.length, 5);
      assert.ok(items.every((item) => item.disabled === true));

      await clickElement(items[1]);
      assert.equal(dom.bridge.invokeCalls.some((call) => call.cmd === "candidate_action"), false);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
