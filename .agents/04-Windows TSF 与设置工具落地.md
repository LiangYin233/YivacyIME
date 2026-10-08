# Yivacy IME：Windows TSF 与设置工具落地

本文件把 Windows 首发前端拆成宿主、组合串、候选窗口、注册安装和设置进程五个边界。TSF 只适配平台；输入规则、候选排序和用户学习仍由 Rust runtime 负责。

## 1. 线程和 COM 模型

- TSF DLL 不创建全局 UI 线程来处理按键；每个 TSF 文档上下文绑定到宿主线程，在该线程完成 COM 回调要求的上下文读写。
- COM 对象使用 `#[implement]` 生成，类工厂显式实现 `DllGetClassObject` 和 `DllCanUnloadNow`；所有引用计数、线程模型和卸载状态有集成测试。
- `ITfThreadMgr` 激活后创建 thread manager event sink、key event sink 和 compartment event sink；停用时按注册逆序解除连接点。
- runtime engine 可以跨 session 共享，但 Session 不跨 TSF 文档上下文共享。设置 IPC、SQLite 写线程和候选绘制不在 key sink 中同步等待。

## 2. 按键处理顺序

当前 `yivacy-tsf` 已实现 COM activation、每个 `ITfContext` 独立 session、`ITfKeyEventSink` 的 TestKey/KeyDown 路由，以及同步 edit session。候选窗口由独立 Tauri/WebView2 UI 渲染，同一份不可变 snapshot 通过版本化本地 IPC 发送。

```text
OnTestKeyDown
  -> 判断 profile 是否消费
  -> 返回是否接管

OnKeyDown
  -> 读取 virtual key / modifiers / unicode
  -> 转换为 Action
  -> Session::handle
  -> 应用 Snapshot
  -> 标记 key handled
```

规则：

1. `OnTestKeyDown` 只能做无副作用判断，不推进代码缓冲、不学习、不刷新窗口。
2. 系统快捷键、AltGr、Ctrl/Alt/Win 组合和应用保留键先走 profile/平台白名单；不消费的键交给宿主。
3. 只在 `OnKeyDown` 成功生成快照后返回 handled；异常时恢复旧快照并交回宿主，避免吞键。
4. `OnKeyUp` 只更新需要长按或修饰键状态的 profile，不触发候选重排。
5. 重入时使用 session revision；旧回调不能覆盖新快照。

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
- 宿主删除或移动光标导致 composition 失效时，session 收到 `Reset`，候选和学习状态一起清理。
- UTF-16 长度由核心快照提供，TSF 层禁止自行按 Rust 字符串字节数计算。

## 4. 候选窗口

候选窗口使用独立的 Tauri/WebView2 窗口，TSF 不包含绘制代码。Tauri 窗口无边框、置顶、不抢焦点；Rust TSF 只发送快照和屏幕锚点，前端负责布局、主题、字体、DPI 和鼠标交互。

窗口职责：

- 根据 `Snapshot` 展示当前页候选、编号、分页状态和可选注释。
- 使用 `ITfContextView::GetTextExt` 获取插入点矩形；失败时回退到宿主窗口客户区或屏幕工作区内的安全位置。
- 监听 DPI、主题、字体和工作区变化，重新计算布局；候选窗口尺寸由候选数、字体度量和最大宽度决定，不能因 hover 抖动。
- 键盘数字、PageUp/PageDown、方向键和 Escape 映射为 `Action`；鼠标点击必须携带当前 revision 和 candidate id。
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

1. 将 DLL、内置 pack、profile manifest 和设置程序安装到版本目录。
2. 使用 TSF 需要的 COM、语言 profile 和描述信息注册；注册操作可重复，卸载时只删除本产品自己的键。
3. 在注册前验证 DLL 位数、签名和依赖；失败时回滚已写入的注册项。
4. 通过 side-by-side 版本目录升级，保留上一版本直到新版本完成启动自检。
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
- 输入服务不接受来自设置 UI 的任意 SQL、文件路径或动态代码；所有路径通过 allowlist 和 canonicalize 校验。
- IPC 失败不会让 TSF 重启；设置程序可以重新连接，输入服务继续使用当前配置。

## 8. 热重载和恢复

设置更新触发本地命名事件。TSF 收到事件后执行：

```text
mark reload_pending
wait until active edit session ends (<= 200 ms)
load and verify new manifest/pack
swap Engine for new sessions
keep existing sessions on old Engine
```

如果新包校验失败，保留旧 engine，设置 UI 显示诊断。若输入服务崩溃，系统重新激活 TSF 后从最后一个 verified manifest 启动；用户 profile 和学习数据库不在 DLL 进程内缓存未提交写入。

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
cargo xtask register --dev
cargo xtask tsf-harness --profile pinyin --script tests/fixtures/basic.json
cargo xtask unregister --dev
```

harness 不依赖 Office 或浏览器，先覆盖状态机和 UTF-16 边界；应用兼容测试再使用真实宿主。
