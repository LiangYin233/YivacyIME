import assert from 'node:assert/strict';
import test from 'node:test';
import { build } from 'esbuild';
import { Window } from 'happy-dom';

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
  const window = new Window();
  for (const name of ['window', 'document', 'navigator', 'HTMLElement', 'Element']) {
    Object.defineProperty(globalThis, name, { configurable: true, value: name === 'window' ? window : window[name] });
  }
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  globalThis.ResizeObserver = class { observe() {} disconnect() {} };
  let measuredRows = 0;
  window.HTMLElement.prototype.getBoundingClientRect = function () {
    if (this.parentElement?.classList.contains('candidate-measure')) measuredRows++;
    return { width: this.classList.contains('candidate-row') ? 70 : 420, height: 92, top: 0, left: 0, right: 420, bottom: 92 };
  };
  Object.defineProperties(window.HTMLElement.prototype, {
    offsetLeft: { configurable: true, get() {
      if (!this.classList.contains('candidate-row')) return 0;
      return [...this.parentElement.querySelectorAll('.candidate-row')].indexOf(this) * 72;
    } },
    offsetTop: { configurable: true, get() { return 0; } },
    offsetWidth: { configurable: true, get() { return this.classList.contains('candidate-row') ? 70 : 0; } },
    offsetHeight: { configurable: true, get() { return this.classList.contains('candidate-row') ? 32 : 0; } },
  });
  const handlers = {}, exits = [], pending = [], viewports = [], selections = [];
  let delaySizing = false;
  let limitsCalls = 0, sizingCalls = 0;
  let maxWindowWidth = 260;
  globalThis.candidateTest = {
    hasTauri: true,
    listen: async (name, handler) => { handlers[name] = handler; return () => {}; },
    invokeSettings: async () => ({candidates_per_page:7, theme:'green', enter_ms:280, exit_ms:280, highlight_ms:140}),
    getCandidateWindowLimits: async () => { limitsCalls++; return {maxWindowWidth,maxWindowHeight:800,displayBounds:{left:0,top:0,right:1000,bottom:800}}; },
    syncCandidateContentSize: () => { sizingCalls++; return delaySizing ? new Promise(resolve => pending.push(resolve)) : Promise.resolve(true); },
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
  const bundled = await build({
    entryPoints: ['src/candidate/CandidateApp.tsx'], bundle:true, write:false,
    format:'esm', platform:'node', jsx:'automatic', packages:'external',
    plugins:[{name:'candidate-native',setup(builder){
      builder.onResolve({filter:/^\.\.\/ipc$/},()=>({path:'ipc',namespace:'candidate-test'}));
      builder.onResolve({filter:/^@tauri-apps\/api\/event$/},()=>({path:'event',namespace:'candidate-test'}));
      builder.onLoad({filter:/.*/,namespace:'candidate-test'},args=>({contents:args.path==='event'
        ? 'export const listen=globalThis.candidateTest.listen;'
        : 'export const {hasTauri,invokeSettings,getCandidateWindowLimits,syncCandidateContentSize,finishCandidateExit,sendCandidate,sendViewport,subscribeCandidate,subscribeCandidateAppend,subscribeCandidateState,subscribeCandidateAnchor,subscribeCandidateDisplayChanged,subscribeCandidateHide,subscribeCandidateIntent}=globalThis.candidateTest;'}));
    }}],
  });
  // A temporary module in this package keeps external React imports shared with the renderer.
  const { writeFile, unlink } = await import('node:fs/promises');
  const modulePath = new URL(`./.candidate-test-${process.pid}.mjs`, import.meta.url);
  await writeFile(modulePath, bundled.outputFiles[0].text);
  const { act, createElement } = await import('react');
  const { createRoot } = await import('react-dom/client');
  const { CandidateApp } = await import(modulePath.href);
  const root = createRoot(window.document.body);
  const snapshot = text => ({visible:true,selectable:true,selected_id:1,anchor:{left:10,top:20,right:10,bottom:40},candidates:[
    {id:1,ordinal:1,text,annotation:null},
    {id:2,ordinal:2,text:'第二项',annotation:null},
    {id:3,ordinal:3,text:'第三项',annotation:null},
  ]});
  const frame = () => document.querySelector('.candidate-frame:not(.candidate-stage)');
  const endExit = () => { const event = new window.Event('animationend',{bubbles:true}); event.animationName='candidate-frame-exit'; frame().querySelector('.candidate-surface').dispatchEvent(event); };
  try {
    await act(async()=>root.render(createElement(CandidateApp)));
    const initialSnapshot = snapshot('旧候选');
    const firstTail = [
      {id:4,ordinal:4,text:'尾部一',annotation:null},{id:5,ordinal:5,text:'尾部二',annotation:null},
    ];
    await act(async()=>handlers.append({native_revision:2,candidates:firstTail}));
    await act(async()=>handlers.snapshot({...initialSnapshot,native_revision:1}));
    assert.equal(viewports.at(-1).page_count,3,'tail events arriving before the initial snapshot are retained');
    const secondTail = {id:6,ordinal:6,text:'第二尾批',annotation:null};
    await act(async()=>handlers.append({native_revision:3,candidates:[secondTail]}));
    assert.equal(viewports.at(-1).page_count,3,'the next tail page extends the current snapshot');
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
    await act(async()=>handlers.append({native_revision:5,candidates:[secondTail]}));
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
    const beforeDuplicate = {limitsCalls,sizingCalls,measuredRows};
    await act(async()=>handlers.anchor({left:10,top:20,right:10,bottom:40},1));
    assert.deepEqual({limitsCalls,sizingCalls,measuredRows},beforeDuplicate);
    delaySizing = true;
    await act(async()=>handlers.snapshot(snapshot('入场期间更新')));
    assert.match(frame().textContent,/入场期间更新/);
    assert.equal(sizingCalls,beforeDuplicate.sizingCalls,'same-sized content appears without a native resize reply');
    assert.equal(limitsCalls,beforeDuplicate.limitsCalls,'same monitor reuses its limits');
    assert.equal(measuredRows-beforeDuplicate.measuredRows,1,'only the changed candidate text is measured');
    delaySizing = false;
    assert.equal(frame().classList.contains('candidate-entering'),true);
    await act(async()=>{ handlers.snapshot({...snapshot('旧候选'),visible:false}); handlers.hide(1,1); });
    const reportedPages = viewports.length;
    delaySizing = true;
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
    delaySizing = false;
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
    await act(async()=>handlers.append({native_revision:3,candidates:[{id:4,ordinal:4,text:'追加候选',annotation:null}]}));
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
    const beforeStateMeasured = measuredRows;
    const beforeStateViewports = viewports.length;
    await act(async()=>handlers.state({state:{visible:true,selectable:true,anchor:{left:100,top:200,right:100,bottom:220}},native_revision:4}));
    assert.equal(measuredRows,beforeStateMeasured,'metadata state keeps the measured candidate layout');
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
    await act(async()=>handlers.append({native_revision:6,candidates:[{id:3,ordinal:3,text:'隐藏期间追加',annotation:null}]}));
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
    const readsBeforeLargePool = measuredRows;
    await act(async()=>handlers.snapshot({...snapshot('批量候选'),candidates:Array.from({length:5422},(_,index)=>({id:index+1,ordinal:index+1,text:'重复候选',annotation:null}))}));
    assert.equal(measuredRows-readsBeforeLargePool,1);
    assert.equal(document.querySelectorAll('.candidate-measure .candidate-row').length,0,'measurement nodes are released after widths are cached');
    assert.ok(frame().querySelectorAll('li').length<=7);
    const beforeDisplayChange = {limitsCalls,sizingCalls,measuredRows,viewports:viewports.length};
    maxWindowWidth = 340;
    await act(async()=>handlers['candidate-display-changed']());
    assert.equal(limitsCalls,beforeDisplayChange.limitsCalls+1);
    assert.equal(sizingCalls,beforeDisplayChange.sizingCalls+1);
    assert.equal(measuredRows,beforeDisplayChange.measuredRows+1);
    assert.ok(viewports.length>beforeDisplayChange.viewports,'a display change applies the resized presentation');
    assert.match(frame().textContent,/重复候选/);
    maxWindowWidth = 1_000;
    await act(async()=>handlers['candidate-display-changed']());
    await act(async()=>handlers.snapshot({...snapshot('分页配置'),selected_id:9,candidates:Array.from({length:10},(_,index)=>({id:index+1,ordinal:index+1,text:`候选${index+1}`,annotation:null}))}));
    assert.deepEqual(viewports.at(-1).visible_ids,[8,9,10]);
    await act(async()=>handlers['candidate-ui-changed']({payload:{candidates_per_page:9,theme:'green',enter_ms:280,exit_ms:280,highlight_ms:140}}));
    assert.deepEqual(viewports.at(-1).visible_ids,[1,2,3,4,5,6,7,8,9]);
    assert.equal(viewports.at(-1).selected_id,9,'changing page size keeps the highlighted candidate');
    assert.equal(frame().querySelectorAll('li').length,9);
    await act(async()=>handlers['candidate-ui-changed']({payload:{candidates_per_page:1,theme:'green',enter_ms:280,exit_ms:280,highlight_ms:140}}));
    assert.deepEqual(viewports.at(-1).visible_ids,[9]);
    assert.equal(viewports.at(-1).page_count,10);
  } finally {
    await act(async()=>root.unmount());
    await unlink(modulePath);
    await window.happyDOM.close();
  }
});
