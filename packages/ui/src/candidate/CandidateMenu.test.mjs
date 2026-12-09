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
};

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

      await act(async () => {
        dom.bridge.emit("candidate-menu-open", target);
      });
      await flushUi(3);

      const items = Array.from(mounted.container.querySelectorAll(".candidate-menu-item"));
      assert.deepEqual(items.map((item) => item.textContent), ["屏蔽", "置顶", "提升排名", "降低排名", "删除该用户词"]);
      assert.equal(mounted.container.querySelector(".candidate-menu-title").textContent, "你好");
      assert.ok(items.every((item) => item.disabled === false));

      await clickElement(items[0]);
      const actions = dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_action");
      assert.equal(actions.length, 1);
      assert.deepEqual(actions[0].args, { candidateId: 12, snapshotRevision: 4, action: "block" });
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
