# 通信协议与示例索引

消息契约以 `yivacy-ipc` 的 Rust 类型和处理入口为准。[JSON 示例集合](protocol-examples.json) 是载荷示例的唯一维护位置，现有编码器往返测试检查 Named Pipe 示例与当前契约的一致性。本文维护帧格式、消息顺序和行为说明。

| JSON 集合 | 查找方式 | 内容 |
| --- | --- | --- |
| `pipe_examples` | `channel`、`label`、`direction` | 引擎与候选通道；`message` 是实际帧载荷 |
| `tauri_examples` | `name` | WebView 命令的 `arguments` / `result` 与事件 `payload` |
| `runtime_config_examples` | `label` | 数据目录中的 `config.json` |

候选示例可使用较早代码的候选内容，用于展示消息形状；示例集合不要求组成可执行的完整会话。

## 帧格式

每个 Named Pipe 帧是 **4 字节大端长度 + UTF-8 JSON**。长度计算 JSON 的 UTF-8 字节数，载荷最大 65,536 字节。JSON 集合中的消息省略二进制长度头；空白排版可以不同。

## 引擎通道

候选结果按传输页发送，每页最多 64 条，单帧上限仍为 65,536 字节。词句候选总计最多 32 项，匹配单字额外保留；传输页大小与候选预算、显示页大小分别独立。超过一页时，server 先连续发送 `candidate-page` 示例所示的 `candidate_page` 响应，最后发送带剩余候选及会话状态的 Update 或 KeyDecision。TSF 在同一次请求的连接锁和超时预算内读取整组帧，按顺序合并后应用视图；其他请求不会插入页序列。断线或终止响应错误会丢弃未完成结果。

`\\.\pipe\YivacyIme.Engine` 由 server 监听。TSF 使用长连接，设置 UI 和工具也可直接连接；每条连接先发送 Hello 并等待 Hello 响应，再按一请求、一响应的顺序通信。引擎服务全局只保留一个活动 session；任一连接成功 Attach 后取得活动 session 的所有权，旧连接的输入会被拒绝。TSF 的每个 key-down 和 key-up（包括字母、编辑键、方向键和快捷键）都会同步发送 RouteKeyEvent；OnTestKeyDown 不做 IPC，只确保随后调用 OnKeyDown。`packages/engine` 中的 `EngineSession` 根据阶段和映射决定消费或交还宿主、提交视图、模式切换或候选导航；server 只适配 IPC 请求与响应。key-up 可执行 key-down 时匹配的 Tap 映射，其 KeyDecision 可携带提交或预编辑视图；普通抬键沿用按下时的消费结果。候选排序仍由 RefreshCandidates 更新。

Attach 创建唯一活动 session 并返回当前状态。输入、编辑、刷新和提交按连接上的请求顺序作用于当前 session；候选提交还要通过当前候选可选状态与候选 ID 检查。没有活动组合时提交返回 `NoComposition`。UTF-16 数组 `[115,104,117]` 表示 `shu`，`[20070]` 表示 `书`。

Apply 的 generation 由 server 分配；成功后现有连接需要重新 Hello 并 Attach。Status 也用于存活探测。Detach 返回 Ack，Shutdown 的确认在进程退出前发送。

设置 UI 使用同一引擎通道管理用户词典。分页查询返回当前层的数据库总数和一页词条；每页最多 8 条，以适配 64 KiB 帧。永久层词条的 `frequency` 为 `null`，调频层返回实际频次。单条删除按层、编码和文本定位，清空请求可指定一层或两层；删除和清空成功返回 Ack。管理请求不需要 Attach。

设置 UI 导出时先由系统保存对话框选择文件，再请求 server 调用学习存储的完整 JSON 导出并写入该路径。导出内容不经过 IPC 帧，因此不受 64 KiB 响应上限限制；写入或学习队列 flush 失败时返回错误，不返回 Ack。

### 按键路由与映射

TSF 在四个按键回调和候选唤醒入口检查 context 的 `GUID_COMPARTMENT_KEYBOARD_DISABLED` 和 `GUID_COMPARTMENT_EMPTYCONTEXT`。任一非零时放行原按键、取消旧组合、隐藏候选并释放本地会话及待处理动作；迟到刷新不能恢复已取消的视图。缺失或未设置的 compartment 不禁用普通编辑器，空焦点沿用原有焦点离开处理。

RouteKeyEvent 的 stroke 保留虚拟键、扫描码、扩展键、重复状态、CapsLock、Unicode 和修饰键。`KeyDecision` 的 `consume` 会由 TSF 吃掉当前按键；`pass_through` 会把原按键交给宿主。若宿主需要接收文本键，而 session 正在组字，`packages/engine` 先在结果中附带提交原始预编辑的 view；快捷键和 F1 等非文本键不会因此提交预编辑。候选导航通过 KeyEffect 交给现有候选 UI；TSF 只把 UI 已确认 navigation_id 的 viewport 发回引擎，用可见候选 ID 解析数字选词。候选窗口确认导航期间，TSF 按原顺序排队安全的文本按键阶段。组字时，Commit/SelectCandidate 的 Down 映射在待确认期间由引擎消费且不执行；这些映射以 Tap 触发时，按下同样先消费 key-down 但保留配对，key-up 按届时的导航状态处理：仍待确认则不执行，已确认则按最新 viewport 执行。无组合时这些映射仍透传。

候选窗口每页最多显示 7 项，仍按可用宽度提前分页。中文组字期间，不带修饰键的 1–7 按当前页编号选词，8、9、0（含数字小键盘）被消费并忽略；候选刷新或导航等待期间同样忽略，按键抬起沿用按下时的消费结果。组合外的数字、Shift 符号和宿主快捷键沿用正常路由；用户自定义映射仍优先匹配。

用户映射保存在数据目录的 `config.json`（`protocol_version: 1`）中的 `key_mappings`。每个映射将按键模式映射到 `insert_code`、`commit_text`、`commit_text_after_composition`、`alternate_text_after_composition`、`move_cursor`、编辑、提交、选词、候选导航、输入模式切换或 `pass_through`。模式可限定虚拟键、扫描码、扩展状态、Unicode、修饰键、输入模式和预编辑状态。`when_composing` 为 `true` 时仅匹配预编辑中，`false` 时仅匹配空闲，省略或 `null` 时不限状态。其余条件重叠时，true/false 两条映射可共存，不限状态的映射与两者均冲突。重叠模式和超过 32 KiB 的映射集合会被拒绝。

首次创建配置时，运行时序列化 `RuntimeConfig::default()`。默认映射在中文模式下提供左右键移动预编辑光标、上下键切换候选及常用标点转换。未按 Shift 的引号键在预编辑中插入 ASCII 单引号 `'` 作为音节分隔符，空闲时交替输出 `‘`、`’`；Shift+引号键交替输出 `“`、`”`。其他标点映射包括弯括号、书名号、方括号引号和逗号、句号、顿号、问号、感叹号、分号、冒号。字母输入和英文模式保持原样。

`commit_text_after_composition` 和 `alternate_text_after_composition` 先提交当前候选再输出标点；候选刷新或导航未完成时提交原拼音再输出。设置页显示当前加载的映射并提供恢复默认映射按钮。已有配置保持原值；修改映射文件或恢复默认映射后，重启引擎生效。

### reset-key-state — TSF -> server

key-up 路由失败时，TSF 发送此请求清理配对状态，同时保留活动组合。

### key-decision-navigate — server -> TSF

TSF 将该导航意图发给候选 UI，并等待带相同 `navigation_id` 的 viewport 确认后再用它解析后续按键。

### input-interrupt — TSF sideband -> server

This request uses a separate pipe connection, so the server can cancel a
matching refresh while the main engine connection is still waiting for its
response. It includes the required physical key phase and the required boolean
`composing` field from TSF. The server uses both values with the runtime
mappings, including `when_composing` conditions, and cancels only when the
mapped action can invalidate the refresh independently of its candidates. Down
mappings are checked on key-down and Tap mappings on key-up; built-in text and
composition edits are checked on key-down. The refresh slot is registered by
client and refresh ID, so an interrupt that arrives just before registration is
retained for that refresh, while an older ID cannot cancel a newer refresh.

## 候选通道

TSF 向窗口传输超过一页的候选结果时，先发送 `candidate-page` 示例中的候选页消息，最后发送带剩余候选和元数据的 Snapshot。每个连接独立合并候选页，只把完整 Snapshot 发布给 WebView；断线丢弃未完成候选页。传输页最多 64 条，显示分页仍由窗口按可用宽度计算、每页最多 7 项。候选页与最终 Snapshot 连续发送，Anchor 和 Intent 不插入其中。

TSF 候选通过 `ITfUIElementMgr` 协商显示权，并提供候选查询、分页、选择、Finalize 和 Abort。允许自绘时 WebView 回报完整 `page_starts`（各页首项的全局索引，不含末尾边界）；`page_starts` 数量必须等于 `page_count`；Snapshot 的 `selected_id` 字段必须提供，以候选 ID 指定初始高亮，无高亮时为 `null`。自绘窗口在该字段为 `null` 且候选非空时默认高亮第一个候选；宿主自绘模式维持无选中，直到用户导航或宿主设置选择。宿主接管时 Snapshot 隐藏自绘窗口，TSF 根据宿主的 `SetPageIndex` 和选择生成 viewport，在本地处理导航，不等待 WebView 确认。宿主尚未设置分页时每页默认七项。`Show` 支持动态切换，UIElement 在候选结束、失焦、禁用输入和停用时结束；保留的旧接口不能控制后续候选。

`\\.\pipe\YivacyIme.Ui` 由单实例 UI 监听，每个 TSF text service 主动连接。UI Hello 没有单独回复，随后直接交换 Candidate 消息。

Snapshot 的 visible 允许显示或要求隐藏；候选为空时窗口保持隐藏，非空候选在前端完成分页和尺寸同步后才显示。selectable 表示当前候选是否对应最新预编辑。候选列表由引擎按评分排序后完整提供，每项包含 ID、序号、文本和可选注释；候选窗口按该顺序分页和高亮，不传输候选类别。后台刷新期间保留旧候选供查看，但窗口禁用点击，UI 路由、TSF 和引擎也拒绝不在当前可选列表中的候选 ID。方向键光标移动不会在主键路由同步解码：候选新鲜时复用当前列表，候选已过期时保留不可选旧列表并在当前 TSF 回调后触发刷新。输入变化在当前 TSF 回调结束后触发后台刷新。每个 TSF 实例只运行一个刷新任务，后续输入合并为最新待刷新目标；完成通知发给当前唤醒窗口，最终只应用仍匹配当前输入的候选。UI 将 Action 和 Viewport 发送给当前快照来源连接；`candidates` 是完整结果，`visible_ids` 是当前页。有效连接上的迟到取消或导航操作作用于当前状态，快照按连接到达顺序应用。

每份 Snapshot 的初始 viewport 使用 `navigation_id=0`。TSF 给导航分配递增的 `navigation_id`，viewport 回传最后应用的编号。TSF 暂存导航之后的按键，直到匹配 `navigation_id` 的报告到达；旧编号报告不能恢复旧页缓存。即使导航被页边界夹住，UI 也必须报告其编号。等待超过 500 ms 时，下一次键回调将结束组合并保留原始预编辑及暂存的输入文本。

导航的 move 和 page 载荷见 JSON 集合中的 `intent-move` 与 `intent-page`；SettingsOpen 只触发设置窗口显示。

## WebView 与 Rust

这一层使用 Tauri 的 `invoke(command, arguments)` 和命名事件。命令参数、返回值和事件 payload 见 JSON 集合的 `tauri_examples`；Tauri 负责自己的传输封装。候选快照、导航、操作和 viewport 按接收顺序处理，并沿当前候选窗口连接路由至其来源 TSF。

### settings_get_state — WebView invoke -> Rust

参数为空，成功返回完整 `SettingsState`。Octagram 模型在 `octagram_models` 中单独列出；`enabled` 至多有一个为 true。`user_dictionary_counts` 来自引擎数据库；引擎服务不可用时该字段为 `null`，设置页据此显示不可用状态且不启动服务。

### settings_get_user_dictionary_page — WebView invoke -> Rust

设置页按层和偏移读取数据库分页；每页最多 8 条。返回结构与引擎分页响应相同。

### settings_export_user_data — WebView invoke -> Rust

参数是系统保存对话框返回的目标路径。成功时返回 `true`；server 完整写入前发生错误时 invoke 会失败。

### settings_reset_user_data — WebView invoke -> Rust

`scope` 可以是 `frequency`、`permanent` 或 `all`。

### settings_import_octagram_model — WebView invoke -> Rust

成功返回完整 `SettingsState`，新模型作为唯一活动模型，并记录名称、字节数和 SHA-256。

### settings_set_octagram_model_enabled — WebView invoke -> Rust

成功返回完整 `SettingsState`；启用其他模型会切换活动模型，停用活动模型会清空选择。

### settings_remove_octagram_model — WebView invoke -> Rust

成功返回完整 `SettingsState`；移除活动模型会清空选择。若引擎正在运行，Rust 会先暂停引擎释放 mmap，再删除文件并恢复引擎。

### settings_set_decode_preferences — WebView invoke -> Rust

接收用户上下文权重和分词边界惩罚，成功返回完整 `SettingsState`；设置写入本地 `config.json`，重启引擎后生效。

### candidate-anchor — Rust event -> WebView

TSF 用当前预编辑光标范围提供锚点，并在活动 context 的布局变化时通过 `Anchor` 消息更新。UI 只接受当前候选来源的锚点，更新位置及显示器限制，保留候选页和选择。坐标暂时不可用时沿用同一组合最近成功的锚点，结束组合后清除。

### candidate_window_limits — WebView invoke -> Rust

参数为当前快照锚点。返回锚点所在显示器工作区允许的最大窗口尺寸，单位为 CSS 像素；无效锚点依次使用光标所在显示器和主显示器。

### candidate_content_size — WebView invoke -> Rust

前端完成非空候选页布局后，请求窗口尺寸并提交对应完整快照。Rust 只接受与当前快照完全一致、可见且候选非空的请求，随后使用快照锚点的工作区限制尺寸、重新定位并显示窗口。前端在确认应用后启动首次入场动画；普通内容更新沿用已显示的窗口。

实际应用尺寸并显示窗口后返回 `true`；快照已过期、隐藏、为空或已清除时返回 `false`，不改变窗口。

## 契约与处理入口

- [引擎消息](../../../../packages/shared/ipc/src/engine.rs)与 [engine host](../../../../packages/server/src/engine_host/backend.rs)。

- [UI 包装](../../../../packages/shared/ipc/src/ui.rs)、[候选消息](../../../../packages/shared/ipc/src/candidate.rs)与 [UI 路由](../../../../packages/ui/src-tauri/src/candidate_pipe.rs)。

- [公共帧收发](../../../../packages/shared/winpipe/src/lib.rs)、[候选窗口命令](../../../../packages/ui/src-tauri/src/candidate_window.rs)、[设置命令](../../../../packages/ui/src-tauri/src/settings/commands.rs)与 [Tauri 命令注册](../../../../packages/ui/src-tauri/src/main.rs)。

### 候选框外观配置

配色与动画由 UI 进程独占，存放在数据目录的 `ui.json`（`schema_version` + `candidate_ui`），不写入 `config.json`，引擎既不读取也不校验它，因此新配色不会影响引擎配置的合法性。`candidate_get_ui_config` 返回当前 `candidate_ui`；`settings_set_candidate_ui` 保存配色及动画时长后返回完整 SettingsState 并广播 `candidate-ui-changed`，不推进引擎 generation。候选窗口先订阅再读取配置，保存后立即应用。配色可选 green / blue / sage / indigo / autumn / lilac / apricot / glacier / coral / dark / ocean / plum，入场和退场为 0–2000 ms，高亮过渡为 0–1000 ms。原生窗口在配置的退场时长后留出 60 ms 再隐藏，期间新候选会取消旧隐藏任务。

`candidate-hide-request` 的 payload 是本次隐藏的 generation。WebView 在退场动画完成时调用 `candidate_finish_exit(generation)`；Rust 仅在 generation 仍匹配时隐藏窗口，接受新的非空可见快照时立即使旧 generation 失效。前端同时取消退场，保留已显示的完整页直到新页尺寸同步完成，直接替换内容；真正退出后再次打开才播放入场动画。刷新期间旧候选保留外观但禁止选择。系统减少动态效果因此可提前结束隐藏；原生退场定时器继续作为回退。
