import "./style.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type ScreenRect = { left: number; top: number; right: number; bottom: number };
type CandidateItem = { id: number; ordinal: number; text: string; annotation?: string | null };
type CandidateSnapshot = {
  protocol_version: number;
  context_id: string;
  revision: number;
  visible: boolean;
  page_index: number;
  page_count: number;
  selected_candidate_id?: number | null;
  anchor: ScreenRect;
  candidates: CandidateItem[];
};

type DictionaryItem = {
  id: string;
  name: string;
  entries: number;
  hash: string;
  license: string;
  enabled: boolean;
  source: string;
};
type UserEntry = { id: string; text: string; code: string; frequency: number; updated: string };
type SettingsState = {
  profile_id: string;
  shortcut: string;
  learning_enabled: boolean;
  data_dir: string;
  log_level: string;
  active_pack: string;
  engine_status: string;
  tsf_status: string;
  dictionaries: DictionaryItem[];
  user_entries: UserEntry[];
};
type SettingsSection = "overview" | "dictionaries" | "user" | "system";

const root = document.querySelector<HTMLElement>("#app-root")!;
const hasTauri = "__TAURI_INTERNALS__" in window;
const isSettings = window.location.hash === "#settings" || new URLSearchParams(window.location.search).has("settings");

const defaultSettings: SettingsState = {
  profile_id: "pinyin",
  shortcut: "Ctrl + Space",
  learning_enabled: true,
  data_dir: "%LOCALAPPDATA%\\YivacyIME",
  log_level: "warn",
  active_pack: "内置中文词库 · 2025.02",
  engine_status: "running",
  tsf_status: "registered",
  dictionaries: [
    { id: "builtin-zh", name: "内置中文词库", entries: 184320, hash: "sha256: 8d93…a21f", license: "MIT", enabled: true, source: "Yivacy 官方" },
    { id: "user-terms", name: "用户词典", entries: 128, hash: "本地生成", license: "用户数据", enabled: true, source: "本机" },
  ],
  user_entries: [
    { id: "1", text: "隐私计算", code: "ysjs", frequency: 42, updated: "今天 09:24" },
    { id: "2", text: "输入法", code: "srf", frequency: 31, updated: "昨天 18:12" },
    { id: "3", text: "候选快照", code: "hxkz", frequency: 18, updated: "3 天前" },
  ],
};

let current: CandidateSnapshot | null = null;
let settings: SettingsState = loadLocalSettings();
let activeSection: SettingsSection = "overview";
let toastTimer: number | undefined;

function cloneDefault(): SettingsState {
  return JSON.parse(JSON.stringify(defaultSettings)) as SettingsState;
}

function loadLocalSettings(): SettingsState {
  try {
    const stored = localStorage.getItem("yivacy-settings");
    if (stored) return { ...cloneDefault(), ...JSON.parse(stored) } as SettingsState;
  } catch {
    // Local preview can run with storage disabled.
  }
  return cloneDefault();
}

function persistSettings() {
  try { localStorage.setItem("yivacy-settings", JSON.stringify(settings)); } catch { /* optional preview persistence */ }
}

function escapeHtml(value: string): string {
  return value.replace(/[&<>"']/g, (character) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[character] ?? character);
}

function showToast(message: string, tone: "success" | "error" = "success") {
  const existing = document.querySelector<HTMLElement>(".toast");
  existing?.remove();
  const toast = document.createElement("div");
  toast.className = `toast toast-${tone}`;
  toast.textContent = message;
  document.body.append(toast);
  window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => toast.remove(), 3200);
}

async function invokeSettings<T>(command: string, args?: Record<string, unknown>): Promise<T | null> {
  if (!hasTauri) return null;
  try { return await invoke<T>(command, args); } catch (error) {
    showToast(`操作失败：${String(error)}`, "error");
    return null;
  }
}

async function refreshSettings() {
  const remote = await invokeSettings<SettingsState>("settings_get_state");
  if (remote) settings = remote;
  persistSettings();
  renderSettings();
}

async function updateSettings(command: string, args: Record<string, unknown>, localUpdate: () => void, message: string) {
  const remote = await invokeSettings<SettingsState>(command, args);
  if (hasTauri && !remote) return;
  if (remote) settings = remote; else localUpdate();
  persistSettings();
  renderSettings();
  showToast(message);
}

function statusLabel(value: string): string {
  return ({ running: "运行中", registered: "已注册", stopped: "已停止", unavailable: "不可用" })[value] ?? value;
}

function renderSettings() {
  document.body.className = "settings-body";
  root.replaceChildren();
  root.innerHTML = `
    <div class="settings-shell">
      <aside class="settings-sidebar">
        <div class="brand"><div class="brand-mark">Y</div><div><strong>Yivacy</strong><span>IME 设置</span></div></div>
        <nav class="settings-nav" aria-label="设置导航">
          ${navButton("overview", "⌂", "输入配置")}
          ${navButton("dictionaries", "▤", "词典管理")}
          ${navButton("user", "⌁", "用户词典")}
          ${navButton("system", "⚙", "数据与诊断")}
        </nav>
        <div class="sidebar-footer"><span class="connection-dot"></span><span>${hasTauri ? "本地服务已连接" : "浏览器预览模式"}</span><span class="protocol">IPC v1</span></div>
      </aside>
      <main class="settings-main">
        <header class="settings-header"><div><div class="eyebrow">YIVACY IME / SETTINGS</div><h1>${sectionTitle()}</h1><p>${sectionDescription()}</p></div><div class="header-actions"><button class="icon-button" id="refresh-button" title="刷新状态" aria-label="刷新状态">↻</button><div class="engine-pill"><span class="status-dot status-${escapeHtml(settings.engine_status)}"></span><span>引擎${statusLabel(settings.engine_status)}</span></div></div></header>
        ${sectionContent()}
      </main>
    </div>`;
  bindSettingsEvents();
}

function navButton(section: SettingsSection, icon: string, label: string): string {
  return `<button class="nav-item ${activeSection === section ? "active" : ""}" data-section="${section}"><span class="nav-icon">${icon}</span><span>${label}</span>${section === "user" && settings.user_entries.length ? `<span class="nav-count">${settings.user_entries.length}</span>` : ""}</button>`;
}

function sectionTitle(): string { return ({ overview: "输入配置", dictionaries: "词典管理", user: "用户词典", system: "数据与诊断" })[activeSection]; }
function sectionDescription(): string { return ({ overview: "选择输入方案，调整快捷键与候选行为。", dictionaries: "管理已安装词库、来源与启用状态。", user: "查看和维护仅保存在本机的学习数据。", system: "检查运行状态、隐私选项与故障诊断。" })[activeSection]; }

function sectionContent(): string {
  if (activeSection === "dictionaries") return dictionariesPage();
  if (activeSection === "user") return userPage();
  if (activeSection === "system") return systemPage();
  return overviewPage();
}

function overviewPage(): string {
  return `<div class="page-stack">
    <section class="section-band profile-band"><div class="section-copy"><span class="section-kicker">CURRENT PROFILE</span><h2>输入方案</h2><p>方案决定编码规则和候选分页方式。切换后会在下一个输入会话生效。</p></div><div class="profile-control"><label for="profile-select">当前方案</label><select id="profile-select"><option value="pinyin" ${settings.profile_id === "pinyin" ? "selected" : ""}>拼音 · pinyin</option><option value="table" ${settings.profile_id === "table" ? "selected" : ""}>通用表格码 · table</option></select><span class="field-hint">内置方案已通过契约校验</span></div></section>
    <section class="content-grid two-columns"><div class="panel"><div class="panel-heading"><div><span class="section-kicker">KEYBOARD</span><h2>快捷键</h2></div><span class="panel-meta">全局</span></div><div class="shortcut-row"><label for="shortcut-input">切换输入法</label><input id="shortcut-input" value="${escapeHtml(settings.shortcut)}" aria-label="切换输入法快捷键"/><button class="secondary-button" id="shortcut-save">保存</button></div><p class="panel-note">快捷键由 Windows 输入服务接管，冲突时以系统设置为准。</p></div><div class="panel"><div class="panel-heading"><div><span class="section-kicker">LEARNING</span><h2>个性化学习</h2></div><label class="toggle"><input id="learning-toggle" type="checkbox" ${settings.learning_enabled ? "checked" : ""}/><span></span></label></div><p class="panel-note">仅记录成功提交的候选，不保存未提交的组合串。</p><div class="metric-line"><span>用户词条</span><strong>${settings.user_entries.length}</strong><span class="metric-muted">已启用</span></div></div></section>
    <section class="panel status-panel"><div class="panel-heading"><div><span class="section-kicker">RUNTIME STATUS</span><h2>运行状态</h2></div><button class="text-button" data-section="system">查看全部状态 <span>→</span></button></div><div class="status-grid"><div class="status-item"><span class="status-icon blue">◎</span><div><span>算法引擎</span><strong>${statusLabel(settings.engine_status)}</strong></div></div><div class="status-item"><span class="status-icon green">✓</span><div><span>TSF 注册</span><strong>${statusLabel(settings.tsf_status)}</strong></div></div><div class="status-item"><span class="status-icon amber">▤</span><div><span>当前词库</span><strong>${escapeHtml(settings.active_pack)}</strong></div></div></div></section>
    <section class="callout"><span class="callout-icon">i</span><div><strong>隐私边界</strong><p>Yivacy 不联网。输入内容只在当前会话内存中处理，学习数据保存在本机用户目录。</p></div><button class="text-button" data-section="system">管理数据 →</button></section>
  </div>`;
}

function dictionariesPage(): string {
  return `<div class="page-stack"><section class="section-band compact-band"><div class="section-copy"><span class="section-kicker">PACK REGISTRY</span><h2>已安装词库</h2><p>词库替换会经过校验并在下一次会话加载，当前输入不会被中断。</p></div><button class="primary-button" id="dictionary-import"><span>＋</span> 导入词库</button></section><section class="panel table-panel"><div class="table-toolbar"><div class="table-summary"><strong>${settings.dictionaries.length}</strong> 个词库 <span>·</span> ${settings.dictionaries.filter((item) => item.enabled).length} 个已启用</div><div class="search-wrap"><span>⌕</span><input id="dictionary-search" placeholder="搜索词库" aria-label="搜索词库"/></div></div><div class="dictionary-list">${settings.dictionaries.map(dictionaryRow).join("")}</div></section><section class="callout"><span class="callout-icon">i</span><div><strong>导入前检查</strong><p>支持经过校验的 YVP 词库包。来源 hash 和许可证信息会随包一起记录。</p></div><button class="text-button" id="dictionary-help">了解格式 →</button></section></div>`;
}

function dictionaryRow(item: DictionaryItem): string {
  return `<div class="dictionary-row" data-name="${escapeHtml(item.name.toLowerCase())}"><div class="dictionary-symbol">${item.name.slice(0, 1)}</div><div class="dictionary-main"><strong>${escapeHtml(item.name)}</strong><span>${escapeHtml(item.source)} · ${item.entries.toLocaleString()} 条</span></div><div class="dictionary-details"><span>${escapeHtml(item.hash)}</span><span class="license">${escapeHtml(item.license)}</span></div><label class="toggle compact-toggle"><input type="checkbox" data-dictionary="${escapeHtml(item.id)}" ${item.enabled ? "checked" : ""}/><span></span></label><button class="row-menu" data-dictionary-info="${escapeHtml(item.id)}" title="查看词库信息" aria-label="查看词库信息">⋯</button></div>`;
}

function userPage(): string {
  const rows = settings.user_entries.length ? settings.user_entries.map((entry) => `<tr><td><strong>${escapeHtml(entry.text)}</strong></td><td><code>${escapeHtml(entry.code)}</code></td><td>${entry.frequency}</td><td>${escapeHtml(entry.updated)}</td><td><button class="row-menu" data-delete-entry="${escapeHtml(entry.id)}" title="删除词条" aria-label="删除词条">×</button></td></tr>`).join("") : `<tr><td colspan="5" class="empty-state">还没有学习词条</td></tr>`;
  return `<div class="page-stack"><section class="section-band compact-band"><div class="section-copy"><span class="section-kicker">LOCAL LEARNING</span><h2>用户词条</h2><p>这些数据只来自你主动提交的候选，可随时导出、删除或清空。</p></div><div class="button-row"><button class="secondary-button" id="user-import">导入</button><button class="primary-button" id="user-export">导出数据</button></div></section><section class="stats-strip"><div><span>词条总数</span><strong>${settings.user_entries.length}</strong></div><div><span>本周新增</span><strong>12</strong></div><div><span>数据空间</span><strong>${settings.user_entries.length ? "48 KB" : "0 KB"}</strong></div></section><section class="panel table-panel"><div class="table-toolbar"><div class="table-summary"><strong>最近使用</strong><span>按提交次数排序</span></div><button class="text-danger" id="user-clear">清空当前方案</button></div><div class="user-table-wrap"><table><thead><tr><th>词条</th><th>编码</th><th>使用次数</th><th>最近使用</th><th></th></tr></thead><tbody>${rows}</tbody></table></div></section><div class="privacy-note"><span class="lock-icon">⌑</span><span>未提交的预编辑文本不会进入用户词典、日志或诊断报告。</span></div></div>`;
}

function systemPage(): string {
  return `<div class="page-stack"><section class="content-grid two-columns"><div class="panel"><div class="panel-heading"><div><span class="section-kicker">PRIVACY</span><h2>数据与隐私</h2></div></div><div class="setting-list"><label class="setting-line"><span><strong>启用个性化学习</strong><small>只记录成功提交的候选</small></span><label class="toggle"><input id="system-learning-toggle" type="checkbox" ${settings.learning_enabled ? "checked" : ""}/><span></span></label></label><div class="setting-line"><span><strong>数据目录</strong><small>${escapeHtml(settings.data_dir)}</small></span><button class="row-menu" id="copy-data-dir" title="复制数据目录" aria-label="复制数据目录">⧉</button></div><label class="setting-line"><span><strong>日志级别</strong><small>日志不含输入原文</small></span><select id="log-level"><option value="error" ${settings.log_level === "error" ? "selected" : ""}>仅错误</option><option value="warn" ${settings.log_level === "warn" ? "selected" : ""}>警告</option><option value="info" ${settings.log_level === "info" ? "selected" : ""}>信息</option></select></label></div></div><div class="panel"><div class="panel-heading"><div><span class="section-kicker">DIAGNOSTICS</span><h2>诊断报告</h2></div></div><p class="panel-note">导出的报告只包含版本、状态和错误码，不包含输入内容。</p><button class="secondary-button full-button" id="diagnostics-export">导出诊断报告 <span>↓</span></button><div class="request-id">最近请求 <code>req-settings-7f2a</code></div></div></section><section class="panel status-panel"><div class="panel-heading"><div><span class="section-kicker">INSTALLATION</span><h2>安装状态</h2></div><button class="text-button" id="rollback-button">回滚上一版本</button></div><div class="install-grid"><div class="install-item"><span class="status-icon green">✓</span><div><span>当前 pack</span><strong>${escapeHtml(settings.active_pack)}</strong><small>已校验 · 可回滚</small></div></div><div class="install-item"><span class="status-icon green">✓</span><div><span>Windows TSF</span><strong>${statusLabel(settings.tsf_status)}</strong><small>配置已生效</small></div></div><div class="install-item"><span class="status-icon blue">●</span><div><span>协议版本</span><strong>Settings v1</strong><small>候选 v1 · 引擎 v1</small></div></div></div></section><section class="danger-zone"><div><span class="section-kicker">DANGER ZONE</span><h2>重置用户数据</h2><p>删除当前方案的学习词条，操作前建议先导出备份。</p></div><button class="danger-button" id="reset-user-data">重置数据</button></section></div>`;
}

function bindSettingsEvents() {
  document.querySelectorAll<HTMLElement>("[data-section]").forEach((button) => button.addEventListener("click", () => {
    activeSection = button.dataset.section as SettingsSection;
    renderSettings();
  }));
  document.querySelector("#refresh-button")?.addEventListener("click", () => void refreshSettings());
  document.querySelector<HTMLSelectElement>("#profile-select")?.addEventListener("change", (event) => {
    const profile = (event.target as HTMLSelectElement).value;
    void updateSettings("settings_set_profile", { profile_id: profile }, () => { settings.profile_id = profile; }, "输入方案已更新");
  });
  document.querySelector("#shortcut-save")?.addEventListener("click", () => {
    const input = document.querySelector<HTMLInputElement>("#shortcut-input");
    const shortcut = input?.value.trim() ?? "";
    if (!shortcut) { showToast("快捷键不能为空", "error"); return; }
    void updateSettings("settings_set_shortcut", { shortcut }, () => { settings.shortcut = shortcut; }, "快捷键已保存");
  });
  ["#learning-toggle", "#system-learning-toggle"].forEach((selector) => document.querySelector<HTMLInputElement>(selector)?.addEventListener("change", (event) => {
    const enabled = (event.target as HTMLInputElement).checked;
    void updateSettings("settings_set_learning", { enabled }, () => { settings.learning_enabled = enabled; }, enabled ? "个性化学习已开启" : "个性化学习已关闭");
  }));
  document.querySelector<HTMLSelectElement>("#log-level")?.addEventListener("change", (event) => {
    const level = (event.target as HTMLSelectElement).value;
    void updateSettings("settings_set_log_level", { level }, () => { settings.log_level = level; }, "日志级别已更新");
  });
  document.querySelectorAll<HTMLInputElement>("[data-dictionary]").forEach((input) => input.addEventListener("change", (event) => {
    const target = event.target as HTMLInputElement;
    const id = target.dataset.dictionary!;
    void updateSettings("settings_set_dictionary_enabled", { id, enabled: target.checked }, () => { const item = settings.dictionaries.find((dictionary) => dictionary.id === id); if (item) item.enabled = target.checked; }, target.checked ? "词库已启用" : "词库已停用");
  }));
  document.querySelector("#dictionary-import")?.addEventListener("click", () => {
    const alias = window.prompt("输入词库路径别名", "imports/my-dictionary.yvp");
    if (!alias) return;
    void updateSettings("settings_import_dictionary", { path_alias: alias }, () => { settings.dictionaries.push({ id: `import-${Date.now()}`, name: "新导入词库", entries: 0, hash: "待校验", license: "待确认", enabled: false, source: alias }); }, "导入任务已提交");
  });
  document.querySelector("#dictionary-help")?.addEventListener("click", () => showToast("YVP 词库包需包含 profile、来源 hash 和许可证信息"));
  document.querySelectorAll<HTMLElement>("[data-dictionary-info]").forEach((button) => button.addEventListener("click", () => { const item = settings.dictionaries.find((dictionary) => dictionary.id === button.dataset.dictionaryInfo); if (item) showToast(`${item.name} · ${item.hash}`); }));
  document.querySelector("#dictionary-search")?.addEventListener("input", (event) => { const query = (event.target as HTMLInputElement).value.toLowerCase(); document.querySelectorAll<HTMLElement>(".dictionary-row").forEach((row) => { row.hidden = !row.dataset.name!.includes(query); }); });
  document.querySelector("#user-export")?.addEventListener("click", () => void exportUserData());
  document.querySelector("#user-import")?.addEventListener("click", () => showToast("请通过后端设置服务导入版本化 JSON", "error"));
  document.querySelector("#user-clear")?.addEventListener("click", () => void clearUserData());
  document.querySelector("#reset-user-data")?.addEventListener("click", () => void clearUserData());
  document.querySelectorAll<HTMLElement>("[data-delete-entry]").forEach((button) => button.addEventListener("click", () => { const id = button.dataset.deleteEntry!; void updateSettings("settings_delete_user_entry", { id }, () => { settings.user_entries = settings.user_entries.filter((entry) => entry.id !== id); }, "词条已删除"); }));
  document.querySelector("#diagnostics-export")?.addEventListener("click", () => void exportDiagnostics());
  document.querySelector("#copy-data-dir")?.addEventListener("click", () => void navigator.clipboard?.writeText(settings.data_dir).then(() => showToast("数据目录已复制")));
  document.querySelector("#rollback-button")?.addEventListener("click", () => showToast("没有可用的回滚操作", "error"));
}

async function clearUserData() {
  if (!window.confirm("确定清空当前方案的全部用户词条吗？此操作无法撤销。")) return;
  await updateSettings("settings_reset_user_data", { profile_id: settings.profile_id }, () => { settings.user_entries = []; }, "用户词典已清空");
}

async function exportUserData() {
  const remote = await invokeSettings<{ operation_id: string }>("settings_export_user_data", { profile_id: settings.profile_id, format: "json" });
  const payload = JSON.stringify({ format_version: 1, schema_version: 1, entries: settings.user_entries }, null, 2);
  const blob = new Blob([payload], { type: "application/json" });
  const link = document.createElement("a"); link.href = URL.createObjectURL(blob); link.download = "yivacy-user-data.json"; link.click(); URL.revokeObjectURL(link.href);
  showToast(remote ? `导出任务 ${remote.operation_id} 已完成` : "用户数据已导出");
}

async function exportDiagnostics() {
  const payload = { product: "Yivacy IME", generated_at: new Date().toISOString(), engine_status: settings.engine_status, tsf_status: settings.tsf_status, profile_id: settings.profile_id, protocol: { settings: 1, candidate: 1, engine: 1 } };
  const blob = new Blob([JSON.stringify(payload, null, 2)], { type: "application/json" });
  const link = document.createElement("a"); link.href = URL.createObjectURL(blob); link.download = "yivacy-diagnostics.json"; link.click(); URL.revokeObjectURL(link.href); showToast("诊断报告已导出");
}

function sendCandidate(action: unknown) {
  if (hasTauri) void invoke("candidate_action", { action }).catch((error) => uiDebug(`candidate action failed: ${String(error)}`));
}
function uiDebug(message: string) { try { console.debug(`[yivacy-candidate] ${message}`); } catch { /* restricted WebView */ } }
// The page only renders content. Hiding and showing belong to the window layer,
// so this surface never toggles its own display state.
function renderCandidate(snapshot: CandidateSnapshot) {
  current = snapshot; uiDebug(`snapshot revision=${snapshot.revision} visible=${snapshot.visible} candidates=${snapshot.candidates.length}`); document.body.className = snapshot.context_id === "preview" ? "candidate-body preview" : "candidate-body"; root.replaceChildren(); if (snapshot.candidates.length === 0) return;
  const list = document.createElement("ol"); list.className = "candidate-list";
  for (const item of snapshot.candidates) { const row = document.createElement("li"); row.className = "candidate-row"; row.classList.toggle("selected", item.id === snapshot.selected_candidate_id); row.innerHTML = `<span class="ordinal">${item.ordinal}</span><span class="text"></span>${item.annotation ? `<span class="annotation"></span>` : ""}`; row.querySelector(".text")!.textContent = item.text; if (item.annotation) row.querySelector(".annotation")!.textContent = item.annotation; row.addEventListener("mousedown", (event) => { event.preventDefault(); if (current) sendCandidate({ type: "select", context_id: current.context_id, revision: current.revision, candidate_id: item.id }); }); list.append(row); }
  root.append(list); const page = document.createElement("div"); page.className = "page-indicator"; page.textContent = `${snapshot.page_index + 1} / ${Math.max(snapshot.page_count, 1)}`; root.append(page);
}

if (isSettings) {
  renderSettings();
  void refreshSettings();
} else {
  window.addEventListener("message", (event) => { if (event.data?.channel === "yivacy-candidate" && event.data.type === "snapshot") renderCandidate(event.data.snapshot as CandidateSnapshot); });
  if (hasTauri) {
    void listen<CandidateSnapshot>("candidate-snapshot", (event) => renderCandidate(event.payload)).then(() => uiDebug("candidate-snapshot listener ready")).catch((error) => uiDebug(`candidate-snapshot listener failed: ${String(error)}`));
    void invoke<CandidateSnapshot | null>("get_candidate_snapshot").then((snapshot) => { if (snapshot) renderCandidate(snapshot); }).catch((error) => uiDebug(`initial snapshot failed: ${String(error)}`));
  }
  renderCandidate({ protocol_version: 1, context_id: "preview", revision: 1, visible: false, page_index: 0, page_count: 0, anchor: { left: 0, top: 0, right: 0, bottom: 0 }, candidates: [] });
}
