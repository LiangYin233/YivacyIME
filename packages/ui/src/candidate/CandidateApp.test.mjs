import assert from 'node:assert/strict';
import test from 'node:test';
import { build } from 'esbuild';
import { installReactDom, mountReactModule } from '../test-support.mjs';

test('candidate event subscriptions release listeners before or after setup completes', async () => {
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { __TAURI_INTERNALS__: {} } });
  const pending = [];
  globalThis.ipcTest = {
    listen: (name, handler) => new Promise(resolve => pending.push({ name, handler, resolve })),
  };
  try {
    const bundled = await build({
      entryPoints: ['src/ipc.ts'], bundle: true, write: false, format: 'esm', platform: 'node',
      plugins: [{ name: 'ipc-native', setup(builder) {
        builder.onResolve({ filter: /^@tauri-apps\/api\// }, args => ({ path: args.path, namespace: 'ipc-test' }));
        builder.onLoad({ filter: /.*/, namespace: 'ipc-test' }, args => ({ contents: args.path.endsWith('/event')
          ? 'export const listen=globalThis.ipcTest.listen;'
          : 'export const invoke=async()=>null;' }));
      } }],
    });
    const ipc = await import(`data:text/javascript;base64,${Buffer.from(bundled.outputFiles[0].text).toString('base64')}`);
    for (const [name, subscribe] of [
      ['candidate-intent', ipc.subscribeCandidateIntent],
      ['candidate-hide-request', ipc.subscribeCandidateHide],
      ['candidate-anchor', ipc.subscribeCandidateAnchor],
      ['candidate-state', ipc.subscribeCandidateState],
    ]) {
      for (const closeBeforeSetup of [false, true]) {
        let released = 0;
        const received = [];
        const unsubscribe = subscribe(payload => received.push(payload));
        const listener = pending.shift();
        assert.equal(listener.name, name);
        const payloads = {
          'candidate-anchor': { anchor: 42, native_revision: 1 },
          'candidate-hide-request': { generation: 42, native_revision: 1 },
        };
        listener.handler({ payload: payloads[name] ?? 42 });
        assert.deepEqual(received, [42]);
        if (closeBeforeSetup) unsubscribe();
        listener.resolve(() => released++);
        await new Promise(setImmediate);
        if (!closeBeforeSetup) unsubscribe();
        assert.equal(released, 1);
      }
    }
  } finally {
    if (previousWindow) Object.defineProperty(globalThis, 'window', previousWindow);
    else delete globalThis.window;
    delete globalThis.ipcTest;
  }
});

test('new candidates interrupt exit while delayed sizing retains the displayed page', async () => {
  const harness = await candidateHarness();
  const { window, act, handlers, exits, pending, viewports, selections, stats, control } = harness;
  const snapshot = text => ({visible:true,selectable:true,selected_id:1,anchor:{left:10,top:20,right:10,bottom:40},candidates:[
    {id:1,text,annotation:null},
    {id:2,text:'第二项',annotation:null},
    {id:3,text:'第三项',annotation:null},
  ]});
  const frame = harness.frame;
  // Tail batches are merged into one render on the next task; await it so the
  // layout, viewport report and size request observe the appended rows.
  const tick = () => new Promise(resolve => setTimeout(resolve, 0));
  const endExit = () => { const event = new window.Event('animationend',{bubbles:true}); event.animationName='candidate-frame-exit'; frame().querySelector('.candidate-surface').dispatchEvent(event); };
  try {
    const initialSnapshot = snapshot('旧候选');
    const firstTail = [
      {id:4,text:'尾部一',annotation:null},{id:5,text:'尾部二',annotation:null},
    ];
    await act(async()=>handlers.append({native_revision:2,candidates:firstTail}));
    await act(async()=>handlers.snapshot({...initialSnapshot,native_revision:1}));
    assert.equal(viewports.at(-1).page_starts.length,3,'tail events arriving before the initial snapshot are retained');
    const secondTail = {id:6,text:'第二尾批',annotation:null};
    await act(async()=>{ handlers.append({native_revision:3,candidates:[secondTail]}); await tick(); });
    assert.equal(viewports.at(-1).page_starts.length,3,'the next tail page extends the current snapshot');
    await act(async()=>handlers.intent({navigation_id:1,nav:{move:{delta:1}}}));
    const duplicateSnapshot = {
      ...initialSnapshot,
      native_revision:3,
      candidates:[...initialSnapshot.candidates,...firstTail,secondTail],
    };
    await act(async()=>handlers.snapshot(duplicateSnapshot));
    assert.equal(viewports.at(-1).navigation_id,1,'a same-revision initial snapshot does not reset navigation');
    assert.equal(viewports.at(-1).selected_id,2);
    const fiveCandidates = [...initialSnapshot.candidates,...firstTail].slice(0,5);
    await act(async()=>handlers.snapshot({...initialSnapshot,native_revision:4,candidates:fiveCandidates}));
    const beforeTailViewport = viewports.length;
    await act(async()=>{ handlers.append({native_revision:5,candidates:[secondTail]}); await tick(); });
    assert.equal(viewports.length,beforeTailViewport+1,'append re-acknowledges the viewport even when its rows are unchanged');
    assert.equal(viewports.at(-1).navigation_id,0);
    assert.deepEqual(viewports.at(-1).visible_ids,[1,2]);
    await act(async()=>handlers.snapshot({...snapshot('过期初始响应'),native_revision:1}));
    assert.match(frame().textContent,/旧候选/);
    assert.equal(frame().classList.contains('candidate-entering'),true);
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),false);
    assert.equal(frame().querySelector('.candidate-highlight').style.transform,'translate3d(0px, 0px, 0)');
    assert.equal(frame().querySelector('.candidate-kind'), null);
    assert.equal(document.querySelector('.candidate-measure .candidate-kind'), null);
    const beforeDuplicate = {limitsCalls:stats.limitsCalls,sizingCalls:stats.sizingCalls,measuredRows:stats.measuredRows};
    await act(async()=>handlers.anchor({left:10,top:20,right:10,bottom:40},1));
    assert.deepEqual({limitsCalls:stats.limitsCalls,sizingCalls:stats.sizingCalls,measuredRows:stats.measuredRows},beforeDuplicate);
    control.delaySizing = true;
    await act(async()=>handlers.snapshot(snapshot('入场期间更新')));
    assert.match(frame().textContent,/入场期间更新/);
    assert.equal(stats.sizingCalls,beforeDuplicate.sizingCalls,'same-sized content appears without a native resize reply');
    assert.equal(stats.limitsCalls,beforeDuplicate.limitsCalls,'same monitor reuses its limits');
    assert.equal(stats.measuredRows-beforeDuplicate.measuredRows,1,'only the changed candidate text is measured');
    control.delaySizing = false;
    assert.equal(frame().classList.contains('candidate-entering'),true);
    await act(async()=>{ handlers.snapshot({...snapshot('旧候选'),visible:false}); handlers.hide(1,1); });
    const reportedPages = viewports.length;
    control.delaySizing = true;
    await act(async()=>handlers.snapshot(snapshot('过期候选')));
    await act(async()=>handlers.snapshot(snapshot('新候选')));
    assert.match(frame().textContent,/入场期间更新/);
    assert.equal(frame().classList.contains('candidate-exiting'),false);
    await act(async()=>endExit());
    assert.deepEqual(exits,[]);
    await act(async()=>pending.shift()(true));
    assert.match(frame().textContent,/入场期间更新/);
    assert.equal(viewports.length,reportedPages);
    await act(async()=>{ for(const resolve of pending.splice(0)) resolve(true); });
    assert.match(frame().textContent,/新候选/);
    assert.equal(frame().classList.contains('candidate-entering'),false);
    control.delaySizing = false;
    await act(async()=>handlers.snapshot({...snapshot('新候选'),selectable:false,selected_id:null}));
    assert.equal(frame().querySelector('li').getAttribute('aria-disabled'),'true');
    assert.equal(frame().querySelector('li').classList.contains('selected'),true);
    await act(async()=>frame().querySelector('li').dispatchEvent(new window.MouseEvent('mousedown',{bubbles:true})));
    assert.deepEqual(selections,[]);
    await act(async()=>handlers.snapshot(snapshot('新候选')));
    await act(async()=>handlers.intent({navigation_id:1,nav:{move:{delta:1}}}));
    assert.equal(viewports.at(-1).navigation_id,1);
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),true);
    assert.equal(frame().querySelector('.candidate-highlight').style.transform,'translate3d(72px, 0px, 0)');
    await act(async()=>handlers.anchor({left:100,top:200,right:100,bottom:220},2));
    assert.match(frame().textContent,/新候选/);
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),false);
    assert.equal(frame().querySelector('.candidate-highlight').style.transform,'translate3d(72px, 0px, 0)');
    assert.equal(viewports.at(-1).navigation_id,1);
    await act(async()=>{ handlers.append({native_revision:3,candidates:[{id:4,text:'追加候选',annotation:null}]}); await tick(); });
    assert.equal(viewports.at(-1).navigation_id,1);
    assert.equal(viewports.at(-1).selected_id,2,'appending a tail keeps the chosen candidate');
    await act(async()=>handlers.snapshot({...snapshot('刷新候选'),selected_id:1}));
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),false);
    assert.equal(frame().querySelector('.candidate-highlight').style.transform,'translate3d(0px, 0px, 0)');
    await act(async()=>handlers.intent({navigation_id:1,nav:{move:{delta:1}}}));
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),true);
    await act(async()=>handlers.intent({navigation_id:2,nav:{move:{delta:1}}}));
    assert.equal(viewports.at(-1).navigation_id,2);
    assert.equal(viewports.at(-1).page_index,1);
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),false);
    const beforeStateMeasured = stats.measuredRows;
    const beforeStateViewports = viewports.length;
    await act(async()=>handlers.state({state:{visible:true,selectable:true,anchor:{left:100,top:200,right:100,bottom:220}},native_revision:4}));
    assert.equal(stats.measuredRows,beforeStateMeasured,'metadata state keeps the measured candidate layout');
    assert.equal(viewports.length,beforeStateViewports,'an identical viewport is not resent for metadata changes');
    assert.equal(viewports.at(-1).navigation_id,2,'state updates preserve navigation acknowledgement');
    assert.equal(viewports.at(-1).selected_id,3,'state updates preserve the current selection');
    assert.equal(frame().querySelector('.candidate-highlight').style.transform,'translate3d(0px, 0px, 0)');
    await act(async()=>handlers.snapshot({
      ...snapshot('批量导航'), candidates:snapshot('批量导航').candidates.slice(0,2),
    }));
    await act(async()=>{
      handlers.intent({navigation_id:1,nav:{move:{delta:1}}});
      handlers.intent({navigation_id:2,nav:{move:{delta:1}}});
    });
    assert.equal(viewports.at(-1).navigation_id,2);
    assert.equal(viewports.at(-1).selected_id,2);
    assert.equal(viewports.at(-1).page_index,0);
    assert.equal(frame().querySelector('.candidate-list-wrap').classList.contains('is-animating-highlight'),true);
    assert.equal(frame().querySelector('.candidate-highlight').style.transform,'translate3d(72px, 0px, 0)');
    const hiddenAnchor = {left:10,top:20,right:10,bottom:40};
    await act(async()=>handlers.state({state:{visible:false,selectable:false,anchor:hiddenAnchor},native_revision:5}));
    await act(async()=>handlers.append({native_revision:6,candidates:[{id:3,text:'隐藏期间追加',annotation:null}]}));
    await act(async()=>handlers.state({state:{visible:true,selectable:true,anchor:hiddenAnchor},native_revision:7}));
    assert.equal(viewports.at(-1).selected_id,2,'reopening after a tail append keeps the selected candidate');
    assert.equal(viewports.at(-1).navigation_id,2,'reopening after a tail append keeps the navigation epoch');
    await act(async()=>handlers.intent({navigation_id:3,nav:{page:{delta:1}}}));
    assert.deepEqual(viewports.at(-1).visible_ids,[3],'tail rows appended while hidden are retained on reopening');
    await act(async()=>handlers.hide(2,8));
    assert.equal(frame().classList.contains('candidate-exiting'),true,'disconnecting the current owner starts the exit animation');
    await act(async()=>handlers.snapshot({...snapshot('断开前的初始响应'),native_revision:7}));
    assert.equal(frame().classList.contains('candidate-exiting'),true,'a delayed initial snapshot cannot restore the disconnected owner');
    await act(async()=>endExit());
    assert.equal(frame(),null);
    assert.deepEqual(exits,[2]);
    await act(async()=>handlers.snapshot(snapshot('再次打开')));
    assert.equal(frame().classList.contains('candidate-entering'),true);
    const readsBeforeLargePool = stats.measuredRows;
    await act(async()=>handlers.snapshot({...snapshot('批量候选'),candidates:Array.from({length:5422},(_,index)=>({id:index+1,text:'重复候选',annotation:null}))}));
    assert.equal(stats.measuredRows-readsBeforeLargePool,1);
    assert.equal(document.querySelectorAll('.candidate-measure .candidate-row').length,0,'measurement nodes are released after widths are cached');
    assert.ok(frame().querySelectorAll('li').length<=7);
    const beforeDisplayChange = {limitsCalls:stats.limitsCalls,sizingCalls:stats.sizingCalls,measuredRows:stats.measuredRows,viewports:viewports.length};
    stats.width = 380;
    await act(async()=>handlers['candidate-display-changed']());
    assert.equal(stats.limitsCalls,beforeDisplayChange.limitsCalls+1);
    assert.equal(stats.sizingCalls,beforeDisplayChange.sizingCalls+1);
    assert.equal(stats.measuredRows,beforeDisplayChange.measuredRows+1);
    assert.ok(viewports.length>beforeDisplayChange.viewports,'a display change applies the resized presentation');
    assert.match(frame().textContent,/重复候选/);
    stats.width = 1_000;
    await act(async()=>handlers['candidate-display-changed']());
    await act(async()=>handlers.snapshot({...snapshot('分页配置'),selected_id:9,candidates:Array.from({length:10},(_,index)=>({id:index+1,text:`候选${index+1}`,annotation:null}))}));
    assert.deepEqual(viewports.at(-1).visible_ids,[8,9,10]);
    await act(async()=>handlers['candidate-ui-changed']({payload:{candidates_per_page:9,theme:'green',enter_ms:280,exit_ms:280,highlight_ms:140}}));
    assert.deepEqual(viewports.at(-1).visible_ids,[1,2,3,4,5,6,7,8,9]);
    assert.equal(viewports.at(-1).selected_id,9,'changing page size keeps the highlighted candidate');
    assert.equal(frame().querySelectorAll('li').length,9);
    await act(async()=>handlers['candidate-ui-changed']({payload:{candidates_per_page:1,theme:'green',enter_ms:280,exit_ms:280,highlight_ms:140}}));
    assert.deepEqual(viewports.at(-1).visible_ids,[9]);
    assert.equal(viewports.at(-1).page_starts.length,10);
  } finally {
    await harness.close();
  }
});

/**
 * Renders CandidateApp against stubbed native APIs so a test can drive
 * snapshots, tail batches and delayed size replies by hand.
 */
async function candidateHarness({ rowWidth = 70, maxWindowWidth = 300 } = {}) {
  const dom = installReactDom();
  const { window } = dom;
  globalThis.ResizeObserver = class { observe() {} disconnect() {} };
  const stats = { measuredRows: 0, limitsCalls: 0, sizingCalls: 0, width: maxWindowWidth };
  window.HTMLElement.prototype.getBoundingClientRect = function () {
    if (this.parentElement?.classList.contains('candidate-measure')) stats.measuredRows++;
    return { width: this.classList.contains('candidate-row') ? rowWidth : 420, height: 92, top: 0, left: 0, right: 420, bottom: 92 };
  };
  Object.defineProperties(window.HTMLElement.prototype, {
    offsetLeft: { configurable: true, get() {
      if (!this.classList.contains('candidate-row')) return 0;
      return [...this.parentElement.querySelectorAll('.candidate-row')].indexOf(this) * (rowWidth + 2);
    } },
    offsetTop: { configurable: true, get() { return 0; } },
    offsetWidth: { configurable: true, get() { return this.classList.contains('candidate-row') ? rowWidth : 0; } },
    offsetHeight: { configurable: true, get() { return this.classList.contains('candidate-row') ? 32 : 0; } },
  });
  const handlers = {}, viewports = [], selections = [], exits = [], pending = [];
  const control = { delaySizing: false };
  globalThis.candidateTest = {
    hasTauri: true,
    listen: async (name, handler) => { handlers[name] = handler; return () => {}; },
    invokeSettings: async () => ({candidates_per_page:7, theme:'green', enter_ms:280, exit_ms:280, highlight_ms:140}),
    watchCandidateTiming: () => {},
    sendCandidateTimingMark: () => {},
    getCandidateWindowLimits: async () => {
      stats.limitsCalls++;
      return {maxWindowWidth:stats.width, maxWindowHeight:800, displayBounds:{left:0,top:0,right:1000,bottom:800}};
    },
    syncCandidateContentSize: () => {
      stats.sizingCalls++;
      return control.delaySizing ? new Promise(resolve => pending.push(resolve)) : Promise.resolve(true);
    },
    finishCandidateExit: generation => exits.push(generation),
    sendCandidate: action => selections.push(action),
    sendViewport: viewport => viewports.push(viewport),
    subscribeCandidate: fn => { handlers.snapshot = fn; return () => {}; },
    subscribeCandidateAppend: fn => { handlers.append = fn; return () => {}; },
    subscribeCandidateAnchor: fn => { handlers.anchor = fn; return () => {}; },
    subscribeCandidateState: fn => { handlers.state = fn; return () => {}; },
    subscribeCandidateDisplayChanged: fn => { handlers['candidate-display-changed'] = fn; return () => {}; },
    subscribeCandidateHide: fn => { handlers.hide = fn; return () => {}; },
    subscribeCandidateIntent: fn => { handlers.intent = fn; return () => {}; },
  };
  const fixture = await mountReactModule({
    entryPoints: ['src/candidate/CandidateApp.tsx'],
    plugins:[{name:'candidate-native',setup(builder){
      builder.onResolve({filter:/^\.\.\/ipc$/},()=>({path:'ipc',namespace:'candidate-test'}));
      builder.onResolve({filter:/^@tauri-apps\/api\/event$/},()=>({path:'event',namespace:'candidate-test'}));
      builder.onLoad({filter:/.*/,namespace:'candidate-test'},args=>({contents:args.path==='event'
        ? 'export const listen=globalThis.candidateTest.listen;'
        : 'export const {hasTauri,invokeSettings,watchCandidateTiming,sendCandidateTimingMark,getCandidateWindowLimits,syncCandidateContentSize,finishCandidateExit,sendCandidate,sendViewport,subscribeCandidate,subscribeCandidateAppend,subscribeCandidateState,subscribeCandidateAnchor,subscribeCandidateDisplayChanged,subscribeCandidateHide,subscribeCandidateIntent}=globalThis.candidateTest;'}));
    }}],
  }, import.meta.url);
  const { root, act, createElement, module: { CandidateApp } } = fixture;
  await act(async()=>root.render(createElement(CandidateApp)));
  return {
    window, act, root, handlers, viewports, selections, exits, pending, stats, control,
    frame: () => document.querySelector('.candidate-frame:not(.candidate-stage)'),
    tick: () => new Promise(resolve => setTimeout(resolve, 0)),
    close: async () => {
      await fixture.close();
      delete globalThis.candidateTest;
      delete globalThis.ResizeObserver;
      await dom.restore();
    },
  };
}

/** A visible selectable snapshot over the supplied row labels. */
function candidateSnapshot(texts, revision, overrides = {}) {
  return {
    native_revision: revision,
    selected_id: 1,
    visible: true,
    selectable: true,
    anchor: { left: 10, top: 20, right: 10, bottom: 40 },
    candidates: texts.map((text, index) => ({ id: index + 1, text, annotation: null })),
    ...overrides,
  };
}

test('the initial snapshot merges earlier metadata and newer tail batches', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, viewports } = harness;
    const hidden = { visible: false, selectable: false, anchor: candidateSnapshot([], 0).anchor };
    await act(async()=> {
      handlers.state({ state: hidden, native_revision: 3 });
      handlers.append({ native_revision: 4, candidates: [{ id: 2, text: '追加候选' }] });
      handlers.append({ native_revision: 1, candidates: [{ id: 9, text: '过期候选' }] });
      handlers.snapshot(candidateSnapshot(['初始候选'], 2));
    });
    assert.equal(harness.frame(), null, 'the queued hidden state takes effect before presentation');
    await act(async()=>handlers.state({ state: { ...hidden, visible: true, selectable: true }, native_revision: 5 }));
    assert.deepEqual(viewports.at(-1).visible_ids, [1, 2]);
    assert.match(harness.frame().textContent, /初始候选.*追加候选/);
    await act(async()=>handlers.snapshot(candidateSnapshot(['迟到响应'], 2)));
    assert.deepEqual(viewports.at(-1).visible_ids, [1, 2]);
    assert.doesNotMatch(harness.frame().textContent, /过期候选|迟到响应/);
  } finally {
    await harness.close();
  }
});

test('a late entrance animation event keeps an active exit in progress', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, exits, window } = harness;
    await act(async()=>handlers.snapshot(candidateSnapshot(['候选'], 1)));
    await act(async()=>handlers.hide(7, 2));
    const endAnimation = name => {
      const event = new window.Event('animationend', { bubbles: true });
      Object.defineProperty(event, 'animationName', { value: name });
      harness.frame().dispatchEvent(event);
    };
    await act(async()=>endAnimation('candidate-frame-enter'));
    assert.equal(harness.frame().classList.contains('candidate-exiting'), true);
    assert.deepEqual(exits, []);
    await act(async()=>endAnimation('candidate-frame-exit'));
    assert.equal(harness.frame(), null);
    assert.deepEqual(exits, [7]);
  } finally {
    await harness.close();
  }
});

test('repeating a composition reuses the widths the previous one measured', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, stats } = harness;
    await act(async()=>handlers.snapshot(candidateSnapshot(['词一','词二','词三'], 1)));
    assert.equal(stats.measuredRows, 3, 'the first composition measures every row');
    await act(async()=>handlers.snapshot(candidateSnapshot(['新一','新二','新三'], 2)));
    assert.equal(stats.measuredRows, 6, 'a different composition measures its own rows');
    await act(async()=>handlers.snapshot(candidateSnapshot(['词一','词二','词三'], 3)));
    assert.equal(stats.measuredRows, 6, 'returning to a measured composition measures nothing');
  } finally {
    await harness.close();
  }
});

test('a display change drops every cached width and re-reports the window size', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, stats } = harness;
    await act(async()=>handlers.snapshot(candidateSnapshot(['词一','词二','词三'], 1)));
    const before = { measuredRows: stats.measuredRows, sizingCalls: stats.sizingCalls, limitsCalls: stats.limitsCalls };
    // The same work area still invalidates the rows: the scale factor may differ.
    await act(async()=>handlers['candidate-display-changed']());
    assert.equal(stats.measuredRows - before.measuredRows, 3, 'every row is measured again');
    assert.equal(stats.limitsCalls - before.limitsCalls, 1);
    assert.equal(stats.sizingCalls - before.sizingCalls, 1, 'the native window is resized without a new measurement');
  } finally {
    await harness.close();
  }
});

test('tail batches keep the size request the first page already sent', async () => {
  const harness = await candidateHarness({ maxWindowWidth: 1_000 });
  try {
    const { act, handlers, stats, control, pending, viewports } = harness;
    control.delaySizing = true;
    const first = ['候选一','候选二','候选三','候选四','候选五','候选六','候选七'];
    await act(async()=>handlers.snapshot(candidateSnapshot(first, 1)));
    assert.equal(stats.sizingCalls, 1);
    assert.equal(harness.frame(), null, 'the window waits for the size reply');

    const tails = [
      [{ id: 8, text: '尾八' }, { id: 9, text: '尾九' }],
      [{ id: 10, text: '尾十' }, { id: 11, text: '尾十一' }],
      [{ id: 12, text: '尾十二' }],
    ];
    const batch = (rows, revision) => ({ native_revision: revision,
      candidates: rows.map(row => ({ ...row, annotation: null })) });
    await act(async()=>{ handlers.append(batch(tails[0], 2)); await harness.tick(); });
    // Two batches delivered in one task merge into a single layout pass.
    await act(async()=>{
      handlers.append(batch(tails[1], 3));
      handlers.append(batch(tails[2], 4));
      await harness.tick();
    });
    assert.equal(stats.sizingCalls, 1, 'appended rows reuse the report in flight');

    await act(async()=>{ pending.shift()(true); });
    assert.notEqual(harness.frame(), null, 'the first reply opens the window with the settled page');
    assert.equal(viewports.at(-1).page_starts.length, 2, 'the shown layout includes every appended row');
  } finally {
    await harness.close();
  }
});

test('a replaced candidate list asks for a new size even when the page measures the same', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, stats, control, pending } = harness;
    control.delaySizing = true;
    await act(async()=>handlers.snapshot(candidateSnapshot(['旧一','旧二','旧三'], 1)));
    await act(async()=>handlers.snapshot(candidateSnapshot(['新一','新二','新三'], 2)));
    assert.equal(stats.sizingCalls, 2, 'a replacement opens a new layout generation');
    await act(async()=>{ pending.shift()(true); });
    assert.equal(harness.frame(), null, 'the superseded reply cannot open the window');
    await act(async()=>{ for (const resolve of pending.splice(0)) resolve(true); });
    assert.match(harness.frame().textContent, /新一/);
  } finally {
    await harness.close();
  }
});

test('showing the window again reports its size even when nothing changed', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, stats } = harness;
    const open = candidateSnapshot(['候选一','候选二','候选三'], 1);
    await act(async()=>handlers.snapshot(open));
    assert.equal(stats.sizingCalls, 1);
    await act(async()=>handlers.snapshot({ ...open, visible: false, native_revision: 2 }));
    await act(async()=>handlers.snapshot({ ...open, native_revision: 3 }));
    assert.equal(stats.sizingCalls, 2, 'a reopened window never trusts the size it applied before hiding');
    assert.notEqual(harness.frame(), null);
  } finally {
    await harness.close();
  }
});

test('a replacement breaks the append chain recorded before it rendered', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, viewports } = harness;
    const seven = ['候选一','候选二','候选三','候选四','候选五','候选六','候选七'];
    await act(async()=>handlers.snapshot(candidateSnapshot(seven, 1)));
    assert.equal(viewports.at(-1).page_starts.length, 4, 'two rows fit on each page');

    // The tail batch is recorded but not rendered yet, so the pagination still
    // covers the previous list when the replacement arrives.
    await act(async()=>handlers.append({ native_revision: 2, candidates: [
      { id: 8, text: '尾八', annotation: null },
    ] }));
    await act(async()=>handlers.snapshot(candidateSnapshot(['新一','新二'], 3)));

    assert.equal(viewports.at(-1).page_starts.length, 1, 'the replacement is paginated on its own rows');
    assert.deepEqual(viewports.at(-1).visible_ids, [1, 2]);
  } finally {
    await harness.close();
  }
});

test('paging reports the shown rows and a click selects its candidate', async () => {
  const harness = await candidateHarness();
  try {
    const { act, handlers, viewports, selections } = harness;
    const texts = Array.from({ length: 10 }, (_, index) => `候选${index + 1}`);
    await act(async()=>handlers.snapshot(candidateSnapshot(texts, 1)));
    assert.deepEqual(viewports.at(-1).visible_ids, [1, 2]);
    await act(async()=>handlers.intent({ navigation_id: 1, nav: { page: { delta: 1 } } }));
    assert.equal(viewports.at(-1).page_index, 1);
    assert.deepEqual(viewports.at(-1).page_starts, [0, 2, 4, 6, 8]);
    assert.deepEqual(viewports.at(-1).visible_ids, [3, 4]);
    await act(async()=>harness.frame().querySelector('li').dispatchEvent(new harness.window.MouseEvent('mousedown', { bubbles: true })));
    assert.deepEqual(selections, [{ type: 'select', candidate_id: 3 }]);
  } finally {
    await harness.close();
  }
});
