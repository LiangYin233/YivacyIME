# Yivacy IME：Windows TSF 与设置工具落地

本文件把 Windows 首发前端拆成后端进程、TSF 桥、候选窗口、注册安装和设置进程五个边界。TSF 只适配平台；输入规则、候选排序和用户学习由独立的后端进程负责。

## 0. 进程与重启范围

三部分各自独立编译和重启，各占 `src/` 下的一个目录，之间只通过 `src/shared/ipc`（包名 `yivacy-ipc`）的版本化契约通信：

| 部分 | 目录 | 工件 | 开发循环 | 重启影响 |
| --- | --- | --- | --- | --- |
| 算法后端 | `src/engine/` | `yivacy-engine.exe` | `.\tools\dev\engine.ps1` | 只重启后端；桥自动重连，宿主与候选窗不受影响 |
| TSF 桥 | `src/tsf/` | `yivacy_tsf.dll` | `.\tools\dev\bridge.ps1` | 需重启 TSF 宿主（ctfmon 与各宿主进程映射着 DLL） |
| 候选窗口 | `src/ui/` | `yivacy-ui.exe` | Vite HMR 或 `.\tools\dev\ui.ps1` | 只重启窗口；后端与桥继续运行 |

约束：

- 桥不创建进程，也不做文件 I/O；后端进程由开发者或后续安装器启动。
- 桥只编译 `src/shared/ipc`。共享 `yivacy-types` 会让任何算法改动触发 DLL 重建，从而要求 TSF 宿主重启。
- 构建产物集中在 `artifacts/`，它同时是开发机上的唯一运行位置：三个 dev 脚本各自构建后把自己的产物刷到该目录并从那里启动；注册的 DLL 也指向 `artifacts\yivacy_tsf.dll`，因此注册路径不随 cargo target 目录变化。
- `cargo xtask package [--debug]` 一次构建全部四件产物（含默认 release、前端资源内嵌的候选窗与 `yivacy.exe`），写出 `manifest.json`（profile、构建时间、git head、每个文件 SHA-256、三个通道协议版本），并把版本化的注册/安装/运行脚本 [`tools/packaging/install.ps1`](../tools/packaging/install.ps1) 写到 `artifacts\install.ps1`（仅多一段标明本次构建的头部）。
- `artifacts\install.ps1` 是这套产物的使用入口：默认校验文件齐全 → 检查注册路径是否就是本目录的 DLL →（需要时，用管理员）`tsf unregister/register/activate` → 启动后端与候选窗并打印后端状态；另有 `-Install`（复制到 `%LOCALAPPDATA%\YivacyIME\bin` 并注册该副本，之后重新打包不会与运行中的进程抢文件）、`-Stop`、`-Unregister`、`-NoStart`、`-Foreground`。首次注册后需重启 ctfmon 与已加载旧 DLL 的宿主，或注销重登。
- `.\tools\dev\status.ps1` 报告三端当前运行的构建（artifacts 各文件与 manifest、后端 pid/启动时间、注册表指向的 DLL、窗口进程、本地管道、后端 status 响应）。

## 1. 线程和 COM 模型

- TSF DLL 不创建全局 UI 线程来处理按键；每个 TSF 文档上下文绑定到宿主线程，在该线程完成 COM 回调要求的上下文读写。
- COM 对象使用 `#[implement]` 生成，类工厂显式实现 `DllGetClassObject` 和 `DllCanUnloadNow`；所有引用计数、线程模型和卸载状态有集成测试。
- `ITfThreadMgr` 激活后创建 thread manager event sink、key event sink 和 compartment event sink；停用时按注册逆序解除连接点。
- 后端进程用单一线程持有 `Engine` 与全部 `Session`，满足 `Session` 的创建线程约束；设置 IPC、SQLite 写线程和候选绘制都不在 key sink 中同步等待。
- 每个 TextService 实例（每个 TSF 线程一份）持有一条引擎通道连接，连接内严格一请求一响应；连接断开即由后端回收该连接的会话。
- 候选窗动作由 HTTP 工作线程入队，但应用它要跑文档 edit session，只能在 TSF 线程执行。TextService 激活时在自己线程上创建一个 message-only 唤醒窗口（`yivacy-tsf::notify`）：工作线程 `PostMessage`，宿主自己的消息泵把它派发回所属线程后执行回调，点击无需等待下一次按键。宿主若不派发消息，点击会在下一次按键时由队列 drain 兜底；唤醒回调带重入保护，不会在按键回调内部嵌套 edit session。

## 2. 按键处理顺序

当前 `yivacy-tsf` 已实现 COM activation、每个 `ITfContext` 一条后端会话、`ITfKeyEventSink` 的 TestKey/KeyDown 路由，以及同步 edit session。候选窗口由独立 Tauri/WebView2 UI 渲染，同一份不可变 snapshot 通过版本化本地 IPC 发送。

```text
OnTestKeyDown
  -> 读缓存的 composing / 候选页 / 高亮序号，本地判定是否接管（不发起 IPC、不创建会话）
  -> 判定为"结束组合串"的键在这里落地（预编辑原样上屏、隐藏候选窗、丢弃会话），再把键交回宿主
  -> 检测到后端失联时先结束遗留组合串

OnKeyDown
  -> 读取 virtual key / modifiers / unicode / CapsLock
  -> 转换为 EngineAction
  -> 需要时 Attach 后端会话，发送 Input{revision, action}
  -> 应用 SessionView（组合串、光标、提交文本）
  -> 转发候选 snapshot
  -> 标记 key handled
```

按键策略（`yivacy-tsf::route_for_key`，纯函数，只用缓存状态）：

```text
无组合串
  小写字母、CapsLock 关、未按 Shift  -> 开始组合串
  CapsLock 开或按住 Shift 的字母      -> 宿主文本，直接打出该字母
  其余键                              -> 宿主

组合串存在
  字母（任何 CapsLock / Shift 状态）  -> 按小写写入组合串（开大写模式不会上屏）
  1-9（未按 Shift）                   -> 提交该序号候选上屏
  方向键 ↑↓←→                         -> 移动候选高亮
  Enter                               -> 提交高亮候选，无高亮则首候选
  Esc / Backspace / Delete            -> 取消 / 删除编码
  PageUp / PageDown                   -> 翻页
  Shift 键、Shift+数字、0、符号键、空格 -> 结束组合串：预编辑原样上屏，键交回宿主
  CapsLock 键、Ctrl/Alt/Win 组合、Tab、Home/End、功能键 -> 透传，组合串不动
```

规则：

1. `OnTestKeyDown` 在会话健康时不做跨进程往返，答案来自缓存状态；两个例外是后端失联后的恢复，以及"该键结束组合串"这一判定——按 TSF 契约，被 TestKeyDown 拒绝的键直接交给宿主、不会再进 `OnKeyDown`，所以文档改动必须落在 TestKeyDown 里，否则宿主会把字符打进仍然存活的组合串；结束组合串本身是幂等的（已结束则不再动），因此对从不调用 TestKeyDown 的宿主（如 wordpad）由 `OnKeyDown` 的同一分支兜底。
2. 系统快捷键、AltGr、Ctrl/Alt/Win 组合和应用保留键先走 profile/平台白名单；不消费的键交给宿主。
3. 只在 `OnKeyDown` 成功生成并应用视图后返回 handled；后端无法应答（未运行、崩溃、超时、协议不匹配）时返回 false 并把键交回宿主，避免吞键。
4. `OnKeyUp` 只更新需要长按或修饰键状态的 profile，不触发候选重排。
5. 重入时使用 session revision；旧回调不能覆盖新快照。
6. 后端失联时，正在组合的预编辑文本原样上屏并结束组合串，随后按键透传；后端恢复后该上下文在下次按键时重新 Attach 全新会话。
7. 数字键提交按当前候选页的 candidate id 进行（与鼠标点击同一条 `CommitCandidateId` 路径），方向键的选中复用 `Action::SelectCandidate`；`TsfKeyEvent.unicode` 报告按键实际打出的字符，`caps_lock` 报告 CapsLock 状态。

## 3. 组合串更新

组合串使用 `ITfContextComposition`/`ITfComposition` 管理，所有文本修改先取得文档锁：

```text
request edit session
  -> validate context and selection
  -> start or reuse composition
  -> SetText(preedit UTF-16)
  -> SetSelection(cursor_utf16)
  -> end edit session
```

- 预编辑串只包含当前未提交输入；候选文本不写入文档。
- 提交时在同一个受控 edit session 中结束 composition 并插入提交文本，避免中间状态被宿主读取。
- 结束组合串的每条路径（提交、取消、按键打断、宿主终止、后端失联、Deactivate）都必须向候选窗口发布一次 `visible=false` 快照：窗口的显示与隐藏只由快照驱动，只清桥内状态会让候选留在屏幕上。
- 宿主删除或移动光标导致 composition 失效时，session 收到 `Reset`，候选和学习状态一起清理。
- UTF-16 长度由核心快照提供，TSF 层禁止自行按 Rust 字符串字节数计算。

## 4. 候选窗口

候选窗口使用独立的 Tauri/WebView2 窗口，TSF 不包含绘制代码。Tauri 窗口无边框、置顶、不抢焦点；Rust TSF 只发送快照和屏幕锚点，前端负责布局、主题、字体、DPI 和鼠标交互。

窗口职责：

- 根据 `Snapshot` 展示当前页候选、编号、分页状态和可选注释。
- 使用 `ITfContextView::GetTextExt` 获取插入点矩形；失败时回退到宿主窗口客户区或屏幕工作区内的安全位置。
- 监听 DPI、主题、字体和工作区变化，重新计算布局；候选窗口尺寸由候选数、字体度量和最大宽度决定，不能因 hover 抖动。
- 键盘数字、PageUp/PageDown、方向键和 Escape 映射为 `Action`；鼠标点击必须携带当前 revision 和 candidate id。
- 鼠标点击经候选 HTTP 通道入队后立刻唤醒 TSF 线程应用（提交该 candidate id）并刷新快照，不需要等下一次按键；窗口不显示时点击不会进入队列。
- 窗口创建、重绘和销毁都在 Tauri UI 线程；runtime 只发送不可变 snapshot。

定位和 UI IPC 失败不应影响组合串。候选窗口不可用时仍可按数字键提交，并把 UI 错误记为非致命诊断。

候选 IPC 使用 `yivacy-settings::CandidateSnapshot` 和 `CandidateAction`：每个显示快照带 `context_id`、`revision`、候选 id 和屏幕矩形；点击回传相同 revision，TSF/core 再次校验后才提交。

## 5. 宿主兼容矩阵

首发测试按能力而不是应用名称记录：

| 类别 | 代表宿主 | 必测能力 |
| --- | --- | --- |
| Win32 | Notepad、Edit 控件 | composition、selection、commit |
| WPF | TextBox、RichTextBox | edit session、焦点切换 |
| WinUI | TextBox、RichEditBox | DPI、异步焦点 |
| Chromium | 地址栏、网页 input/textarea | 浏览器进程隔离、候选定位 |
| Office | Word、Excel | 复杂 selection、撤销/重做 |
| 不支持类别 | 控制台、独占全屏程序 | 明确记录为平台限制，不伪造成功 |

每类保留最小复现程序和自动化步骤，失败报告包括宿主类别、Windows build、TSF profile、动作序列和错误码，不包含文档文本。

## 6. Profile 注册和安装

安装器负责：

1. 将 DLL、内置 pack、profile manifest 和设置程序安装到唯一的产品目录 `%LOCALAPPDATA%\YivacyIME\bin`。
2. 使用 TSF 需要的 COM、语言 profile 和描述信息注册；注册操作可重复，卸载时只删除本产品自己的键。
3. 在注册前验证 DLL 位数、签名和依赖；失败时回滚已写入的注册项。
4. 升级就地替换同一目录内的文件：被宿主进程映射的 DLL 先改名为 `<name>.retired` 再落盘新副本，激活并重启 TSF 宿主后清理；磁盘上不保留可再次注册的旧版本。
5. 用户数据位于 `%LOCALAPPDATA%\YivacyIME`，卸载默认保留，提供单独的清理选项。

注册/卸载命令由 `yivacy-cli` 封装，输出稳定退出码和 rollback id；不要求用户手动修改注册表。

## 7. 设置工具和本地 IPC

Tauri 2 设置工具只调用版本化命令接口：

```text
settings.get_state() -> StateSnapshot
settings.validate_profile(input) -> DiagnosticReport
settings.import_dictionary(request) -> ImportJob
settings.activate_pack(pack_id) -> OperationResult
settings.reset_user_data(profile_id) -> OperationResult
settings.export_user_data(profile_id, format) -> ExportResult
```

IPC 约束：

- 仅监听当前用户 SID 的本地端点，启动时随机生成 session token；请求带 protocol version、request id 和 deadline。
- 每个请求限制大小、执行时间和并发数；长导入返回 job id，设置程序轮询状态，不阻塞窗口。
- 返回结构只包含诊断、计数和路径别名；原始词文本只有在用户主动编辑或导出时返回。
- 设置请求由后端进程服务，桥不参与该通道；后端不接受任意 SQL、文件路径或动态代码，所有路径通过 allowlist 和 canonicalize 校验。
- IPC 失败不会让 TSF 重启；设置程序可以重新连接，后端继续使用当前配置。

## 8. 热重载和恢复

后端进程是算法的唯一宿主，因此重新加载由它的生命周期完成：

```text
developer restarts yivacy-engine (tools\dev\engine.ps1)
  -> 旧连接断开，后端回收该连接的会话
  -> 桥在下一次按键回调检测到连接变化
  -> 结束遗留组合串（预编辑文本原样上屏）并清空缓存视图
  -> 监控线程重连后，上下文在下次按键时 Attach 全新会话
```

如果新包校验失败，`yivacy-engine` 以退出码 4 结束并保留旧进程；桥在无后端时把按键交回宿主。若后端崩溃，桥不吞键，`tools\dev\status.ps1` 显示后端不在运行；重新启动后输入立即恢复。用户 profile 和学习数据库不在 DLL 进程内缓存未提交写入。

引擎通道的请求/响应契约见 `yivacy-ipc::engine`：连接首帧必须是 `Hello`（带 protocol version、client id、client build），版本不匹配由双方各自拒绝；`Attach` 幂等；`Input` 携带 revision，陈旧 revision 返回可读错误码；连接断开即回收会话；单帧上限 64 KiB，单引擎上下文上限 256。

## 9. 设置页范围

首发页面：

- 当前 profile 和快捷键；
- 词典导入、启用、禁用、来源 hash 和许可证状态；
- 用户词典查看、删除、导入、导出和清空；
- 学习开关、数据目录、日志级别和诊断导出；
- 当前 pack、engine、TSF 注册状态和回滚按钮。

每个有副作用的操作显示影响范围和结果，错误提供可复制的 request id；界面不展示输入原文作为“帮助示例”。

## 10. Windows 调试工具

仓库提供最小 Win32 harness：启动指定 profile、发送确定性按键序列、读取 composition/candidate/commit 事件并输出 JSON。开发命令：

```text
cargo xtask package [--debug]                # 构建全部产物到 artifacts/ + manifest.json
cargo xtask check-boundaries                 # 强制三端依赖缝
.\tools\dev\engine.ps1                       # 重建并重启后端进程（落地到 artifacts/）
.\tools\dev\bridge.ps1 [-Register -Activate] # 重建 DLL 并重新加载（需重启 TSF 宿主）
.\tools\dev\ui.ps1 [-Preview]                # 只重启候选窗口（dev 构建，依赖 Vite）
.\tools\dev\status.ps1                       # artifacts 内容与三端当前运行的构建
.\tools\dev\windows-tsf-smoke.ps1            # WinForms 宿主端到端验收（报告写到 build/）
cargo xtask tsf-harness --profile pinyin --script tests/fixtures/basic.json
cargo xtask register --dev
cargo xtask unregister --dev
```

`windows-tsf-smoke.ps1` 需要 profile 已注册、后端与候选窗已启动；先后端在/不在两种状态各跑一次，分别验证提交路径与"无后端时不吞键"。

harness 不依赖 Office 或浏览器，先覆盖状态机和 UTF-16 边界；应用兼容测试再使用真实宿主。跨进程契约由 `yivacy-engine` 的 `engine_pipe` 集成测试（真实进程 + 重启恢复）与 `yivacy-tsf` 的 `engine_process_pairing` 测试（真实桥客户端 + 真实后端）覆盖，两者都不需要启动 TSF。
