# Yivacy IME：算法与架构方案

## 1. 产品定义

Yivacy IME 是一款纯本地输入法：核心引擎使用 Rust，算法和数据层保持跨平台，第一阶段只实现 Windows 前端。项目不依赖云端服务，不上传输入内容，也不把在线大模型放入输入链路。

Rime 只承担**字表和词典来源**的角色。Yivacy 不实现 Rime schema、Lua、patch、processor、translator、filter 或 Rime 私有 userdb 的兼容。这样可以把兼容范围变成可测试的数据导入功能，而不是复制整个 librime 运行时。

推荐的第一版路线：

1. Rime `*.dict.yaml` 和同类 YAML 字表在构建阶段导入，编译成 Yivacy Pack（`.yvp`），运行时不解析 YAML。
2. 使用代码 Trie/FST、候选图、Viterbi/小 beam 搜索、n-gram 和本地用户学习，获得可解释且低延迟的智能排序。
3. Windows 输入服务用 Rust `windows` crate 实现 TSF；设置工具用 Tauri 2 + React，所有算法仍在 Rust。
4. 先完成拼音和通用表格码两条稳定路径，再增加双拼、五笔等 profile；神经模型只作为可关闭的后续重排器。

建议的首发验收目标（普通四核 Windows 笔记本、约 100 万词条）：

| 指标 | 目标 |
| --- | --- |
| 按键到候选快照 P50 | < 1 ms |
| 按键到候选快照 P95 | < 5 ms |
| 按键到候选快照 P99 | < 10 ms |
| 引擎基础常驻内存 | < 80 MB（不含映射文件页） |
| 已编译包首次加载 | < 300 ms |
| 运行时网络访问 | 0 |

## 2. Rime 字表和词典导入

### 2.1 支持范围

`yivacy-cli` 提供独立导入器，支持常见 Rime 字典 YAML 的数据部分：

- YAML 头部的 `name`、`version`、`sort`、`columns`、`use_preset_vocabulary` 等元数据。
- `columns` 指定的文本、编码、权重列；不假设列的固定顺序。
- 以空格或制表符分隔的词条、注释、空行、Unicode 文本和重复词条。
- 多个字表/词典的合并、优先级、重复项处理和权重归一化。
- 没有显式权重时按文件顺序生成稳定的默认权重。

典型词条会被规范化为：

```text
text: "输入法"
code: "shurufa"
weight: 120
source: "rime/luna.dict.yaml"
```

导入器不执行 Rime schema，也不解释 Rime 的按键规则。Rime 词典本身通常不包含完整的代码分段和按键语义，因此用户需要在 Yivacy 中选择一个代码 profile。

### 2.2 Yivacy Code Profile

代码 profile 是 Yivacy 自己的最小配置，负责定义代码字母表、分段方式和候选策略。首发内置：

- `pinyin`：拼音音节分段，支持全拼、简拼和可配置模糊对。
- `double_pinyin`：双拼键位映射后进入拼音音节层。
- `table`：通用表格码，支持定长、分隔符和最大长度约束。

自定义 profile 使用简单的 TOML/YAML，不承诺 Rime schema 语义。例如：

```yaml
id: pinyin
alphabet: abcdefghijklmnopqrstuvwxyz
segmentation: syllable
max_code_length: 32
fuzzy:
  - [n, l]
  - [in, ing]
candidate_page_size: 9
```

字表和词典只提供 `text/code/weight`；profile 决定如何把用户按键变成查询代码。该边界既能导入 Rime 数据，也不会把 Rime 的配置运行时带入 Yivacy。

### 2.3 导入命令和诊断

```text
yivacy dict check <file-or-dir>
yivacy dict import-rime <file-or-dir> --profile pinyin --out <pack.yvp>
yivacy pack inspect <pack.yvp>
yivacy user import <file> --format tsv|jsonl
```

检查报告必须指出文件、行号、字段和处理结果：缺少 `columns`、列数不一致、非法权重、重复编码、空文本、未知 YAML 节点都不能静默忽略。原始文件哈希和导入器版本写入 `.yvp`，方便复现。

不支持的内容：Rime schema、`__include`、patch、Lua、第三方插件、Rime 二进制 userdb、`speller/algebra` 和 Rime 专用格式化规则。用户词典使用 Yivacy 自己的 SQLite 数据库；可以从 TSV/JSONL 导入文本和词频。

## 3. 算法选择

### 3.1 输入处理

平台事件先统一为：

```rust
struct KeyStroke {
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: Modifiers,
    timestamp_ms: u64,
}
```

随后由 profile 处理快捷键、大小写、退格、分隔符、候选选择和提交动作。运行时只执行已编译的有限状态规则，不在每次按键时解释通用正则表达式。

### 3.2 代码分段

从代码串的每个位置沿 Trie 向前查找，生成 `start -> end` 的代码边。拼音保留代价最低的前 8 个分段；表格码按 profile 的定长或分隔符约束直接分段。每一条边记录模糊或纠错惩罚，精确匹配永远优先。

### 3.3 词典索引

构建阶段将代码映射到连续词条范围：

```text
code -> (entry_offset, entry_count)
entry -> (word_id, text_offset, text_length, base_weight, flags)
```

代码索引使用 FST 或双数组 Trie；文本和词条属性放在紧凑只读段中，通过 `memmap2` 映射。精确代码查找是主路径，前缀查询只用于补全和诊断。

### 3.4 候选图和解码

对每条代码边取前 32 个词条，形成候选图；单段输入走快速路径，整句输入使用 Viterbi 取得最佳路径，并用 beam 保留最多 64 条部分路径以生成候选列表。

候选路径的基础分数：

```text
score(path) =
    w_dict    * log1p(dictionary_frequency)
  + w_user    * log1p(user_frequency)
  + w_recent  * recency_boost
  + w_bigram  * log P(word_i | word_{i-1})
  + w_trigram * log P(word_i | word_{i-2}, word_{i-1})
  + w_seg     * segmentation_cost
  + w_fuzzy   * fuzzy_penalty
  + w_edit    * edit_distance_penalty
```

权重和 n-gram 结果在包中量化保存。缺少上下文时回退到 unigram；未登录词使用字级模型或固定惩罚。输入长度、边数、beam 宽度和总时间都有硬上限。

### 3.5 智能能力分层

首发提供以下本地能力：

- 上下文整句排序。
- 简拼、双拼和可配置模糊音。
- 仅在精确召回不足时启用的编辑距离 1 错拼修复。
- 用户短语、最近使用提升和按 profile 的词频学习。
- 中英文、数字、符号和 emoji 的混合输入。

后续如果离线评测证明有明显收益，再增加一个小型量化重排器，只对前 64 个候选运行，超时立即回退到 n-gram。模型不能阻塞 TSF 回调，也不能联网。

## 4. 总体架构

```text
Windows TSF Rust DLL
  |- key event / composition / candidate popup
  `- yivacy-ffi
        |
        v
Rust yivacy-runtime
  |- Session 状态机
  |- KeyNormalizer / Processor
  |- Segmentor
  |- Translator / CandidateGraph
  |- Ranker / Decoder
  |- Formatter
  `- UserOverlay
        |
        +--> immutable .yvp pack (mmap)
        +--> user profile SQLite WAL
        `--> optional local reranker

Tauri 2 + React settings app
  `- 通过 CLI/本地 IPC 管理 profile、词典、导入导出和诊断
```

### 4.1 Rust workspace

```text
crates/
  yivacy-types       # KeyStroke, Segment, Candidate, Snapshot
  yivacy-profile     # 代码 profile 和输入规则
  yivacy-dict        # Rime 字表/词典导入、清洗、诊断
  yivacy-compile     # Trie/FST、n-gram、.yvp 写入
  yivacy-pack        # .yvp 校验和 mmap 视图
  yivacy-input       # 按键归一化、分段、纠错
  yivacy-model       # 候选图、评分、Viterbi/beam
  yivacy-user        # SQLite WAL、词频、导入导出
  yivacy-runtime     # Engine、Session、缓存和生命周期
  yivacy-ffi         # 稳定 C ABI，供 TSF 和设置工具调用
  yivacy-tsf         # Windows TSF cdylib
tools/yivacy-cli     # 导入、构建、诊断和基准命令
apps/yivacy-settings # Tauri 2 + React
tests/fixtures       # Rime 词典、golden snapshot、压力数据
```

核心 crate 不引用 Windows。`yivacy-tsf` 只依赖 `yivacy-ffi`；设置程序通过 CLI 或本地 IPC 调用同一套 Rust 服务接口。

### 4.2 生命周期和状态

- `Engine`：进程级共享，只读加载 `.yvp` 和 n-gram。
- `Session`：每个 TSF 文档上下文独立，保存代码缓冲、光标、分段和候选页。
- `UserOverlay`：内存中的用户词频快照；提交事件进入无阻塞队列，由单一写线程批量写 SQLite。
- `Snapshot`：一次动作产生的不可变候选快照，宿主复制后更新组合串和候选窗口。

```text
Idle -> Composing -> CandidateVisible -> Selecting -> Commit -> Idle
                  \-> Cancel ----------------------------/
```

平台宿主只发送 `Action`，不直接改代码缓冲和候选排序。

## 5. Windows 前端：Rust TSF 与 Tauri 候选窗

### 5.1 技术决策

基线选择 **Rust `windows` crate + `windows-core`** 作为输入服务技术栈。原因是：

- 核心、Windows 宿主、构建、测试和发布都能由 Cargo 统一驱动。
- `windows` crate 提供 Windows SDK 的类型化绑定，COM 接口签名在编译期暴露问题。
- Agent 可以在同一 workspace 中修改核心、FFI 和 TSF，并用 `cargo check/test/build` 快速验证。
- Windows 特有代码集中在 `yivacy-tsf`，以后替换 Linux/macOS 宿主不会影响算法层。

TSF 的 COM 类使用 `#[implement(...)]` 和显式 `DllGetClassObject`/`DllCanUnloadNow`；所有 COM 回调只做事件转换、组合串更新和候选窗口刷新。若某个 TSF 接口在 windows-rs 绑定中存在缺口，只增加局部的 `windows-sys`/ABI 封装，保持宿主边界清晰。

### 5.2 TSF 宿主职责

TSF 实现范围：

- `ITfTextInputProcessor`/`ITfTextInputProcessorEx`：激活、停用、线程绑定。
- `ITfKeyEventSink`：将 `OnTestKeyDown`、`OnKeyDown`、`OnKeyUp` 转为 `Action`。
- `ITfContextComposition`、`ITfComposition`：创建、更新和结束组合串。
- 焦点、文档上下文和 session 生命周期管理。
- COM 类工厂、语言 profile 注册、卸载和故障保护。

候选窗口使用独立的 Tauri 2/WebView2 进程。TSF 只通过版本化命名管道发送不可变候选快照和屏幕锚点，Tauri 前端负责候选列表布局、主题、DPI、鼠标点击和显示隐藏；动作回传时携带 `context_id`、`revision` 和 `candidate_id`，由 TSF/runtime 再次校验。

处理流程：

```text
TSF key event
  -> KeyStroke / Action
  -> yivacy_session_handle()
  -> Snapshot
  -> SetText / SetSelection
  -> candidate popup update
  -> commit or keep composition
```

组合串和提交必须通过 TSF context 完成，不能用模拟键盘替代。第一版以支持 TSF 的 Win32、WPF、WinUI、Chromium 和 Office 为目标；不支持 IME 的控制台或特殊全屏程序单独记录，不污染核心接口。

### 5.3 设置工具

设置程序采用 Tauri 2 + React/TypeScript，运行在独立进程，不参与按键热路径。首版页面只包含：profile 选择、词典导入/启用/禁用、用户词典编辑、导入导出、隐私开关、诊断日志和重载。

输入服务和设置程序之间使用版本化本地 IPC 或 `yivacy-cli` 子进程，不共享 SQLite 连接。设置变更写入临时文件并原子替换，再通过命名事件通知 TSF 重载。

### 5.4 Agent 开发工作流

```text
cargo xtask check       # Rust workspace、格式和 lint
cargo xtask build-pack  # 导入 Rime 词典并生成 .yvp
cargo xtask test-core   # golden、算法和性能测试
cargo xtask build-win   # Windows TSF cdylib + Tauri settings
cargo xtask register    # 测试机注册/卸载 TSF profile
```

核心测试可以在不启动 TSF 的情况下运行；Windows 集成测试使用一个最小 Win32 编辑框宿主验证组合串、提交和候选窗口。这样 Agent 每次改动都有可重复的编译、单元、golden 和集成检查。

## 6. 数据和用户学习

### 6.1 `.yvp` 包布局

```text
Header
  magic / format_version / profile_id / source_hash / checksum
Profile section
  alphabet / segmentation / fuzzy rules / key actions
Code index
  FST or double-array Trie -> candidate range
Entry section
  UTF-8 text / word_id / base_weight / flags
Model section
  unigram / bigram / trigram / quantized weights
Optional section
  reverse lookup / emoji / local reranker metadata
```

每个 section 有长度、版本和校验和。加载器拒绝未知必需版本；包损坏时继续使用上一版本。词典包和用户数据库分开升级。

### 6.2 用户数据库

用户数据放在 `%LOCALAPPDATA%\\YivacyIME\\profiles`，使用 SQLite WAL：

```sql
CREATE TABLE user_entry(
  profile_id TEXT NOT NULL,
  code TEXT NOT NULL,
  text TEXT NOT NULL,
  frequency INTEGER NOT NULL,
  last_used INTEGER NOT NULL,
  source INTEGER NOT NULL,
  PRIMARY KEY(profile_id, code, text)
);

CREATE TABLE context_count(
  profile_id TEXT NOT NULL,
  prev1 INTEGER NOT NULL,
  prev2 INTEGER NOT NULL,
  word INTEGER NOT NULL,
  count INTEGER NOT NULL,
  PRIMARY KEY(profile_id, prev1, prev2, word)
);
```

提交时只更新内存 delta，后台批量落盘；计数有衰减和上限。默认不记录未提交的原始输入，提供清空、导出和禁用学习功能。

## 7. 测试与评测

### 7.1 正确性

- Rime 字典 YAML：`columns`、缺省权重、重复项、空行、注释、Unicode 和错误行号。
- profile：全拼、双拼、表格码、定长和可变长分段、模糊音、错拼。
- golden snapshot：固定按键序列、用户状态和 profile，验证 preedit、候选顺序和提交文本。
- TSF：记事本、Win32 编辑框、WPF、WinUI、Chromium、Office 等类别。
- FFI/崩溃：错误句柄、并发释放、损坏包、超长输入、异常 Unicode 和热重载。

### 7.2 性能

在 10 万、50 万、100 万和 300 万词条上测量：启动、mmap、按键 P50/P95/P99、峰值内存、候选构建分配次数、整句解码和用户写入延迟。精确命中、零命中、模糊命中、连续退格必须分别有基线。

### 7.3 质量

统计 Top-1、Top-5、整句准确率、平均候选位置、模糊输入召回率和学习前后变化。离线语料记录来源和许可证；用户数据不回传。

## 8. 分阶段实施

### M0：工程骨架（1 周）

- Cargo workspace、`yivacy-types`、FFI、CI 和 `cargo xtask`。
- 最小 profile、`Session -> Snapshot`、内置词典和基准框架。
- `yivacy-tsf` 空服务，验证注册、激活和卸载。

### M1：字表/词典和单段输入（2-3 周）

- Rime YAML 字典导入、诊断、`.yvp`、FST/Trie 查找。
- 拼音或通用表格码 profile 的按键、候选、退格和提交。
- Rust TSF 组合串和候选窗口。

交付：可以在常见 Windows 编辑器中完成单段输入的开发版。

### M2：上下文和本地学习（2-3 周）

- 候选图、Viterbi/beam、unigram/bigram/trigram。
- SQLite 用户词典、最近使用、导入导出和崩溃恢复。
- 性能基线、golden fixtures 和 TSF 多应用测试。

### M3：智能输入和设置工具（2-4 周）

- 简拼、双拼、模糊音、编辑距离 1、混合输入。
- Tauri 设置程序、profile 管理、词典管理、诊断和日志脱敏。
- 安装包、自动重载、DPI 和候选窗口体验优化。

### M4：可选高级重排

- 只有离线评测证明收益明显时才加入量化重排器。
- 模型独立安装、可关闭、受严格延迟预算保护。

## 9. 风险与处理

| 风险 | 处理 |
| --- | --- |
| Rime 词典格式存在变体 | 按 `columns` 解析，逐行诊断，保留源哈希和导入版本 |
| 字典没有代码分段规则 | 由 Yivacy profile 提供代码字母表、分段方式和候选策略 |
| Rust TSF COM 实现复杂 | `yivacy-tsf` 独立 crate、最小接口、compile-time bindings、Win32 测试宿主 |
| TSF 宿主行为不一致 | 维护应用兼容矩阵，核心只接收 Action 和输出 Snapshot |
| 词典过大 | mmap、紧凑索引、按 profile 加载、限制模型常驻内存 |
| 用户学习导致排序漂移 | 衰减、权重上限、可诊断、一键重置 |
| “智能”增加延迟 | 有限分支、固定 beam、硬超时、可回退的可选重排器 |
| FFI/COM 崩溃 | POD/opaque handle、错误码、`catch_unwind`、ASan/故障转储 |

## 10. 首发应冻结的接口

```text
YivacyEngine::load(pack_dir, profile_dir) -> Engine
Engine::new_session(profile_id) -> Session
Session::handle(Action) -> Snapshot
Session::commit(candidate_id | raw_text) -> CommitResult
```

C ABI 只暴露 opaque handle、POD 参数和调用方提供的 UTF-16 buffer，不暴露 SQLite、FST、YAML 节点或 Rust trait：

```text
yivacy_engine_load
yivacy_session_new
yivacy_session_handle
yivacy_session_snapshot_copy_utf16
yivacy_session_commit
yivacy_session_free
```

最终工程判断：**Yivacy IME 的首发价值来自稳定的数据导入、可解释的候选图、本地学习和可测量的低延迟；Rime 只作为字表/词典来源，Windows 前端采用 Rust 单语言实现以降低 Agent 开发和验证成本。**

## 11. 参考资料

- Rime/librime：<https://github.com/rime/librime>
- Rime 官方文档：<https://github.com/rime/home/wiki>
- Microsoft Text Services Framework：<https://learn.microsoft.com/en-us/windows/win32/tsf/about-text-services-framework>
- Microsoft TSF 文档目录：<https://learn.microsoft.com/en-us/windows/win32/tsf/text-services-framework>
- Rust `windows` crate：<https://docs.rs/windows>
- Rust `fst` crate：<https://docs.rs/fst>
- SQLite WAL：<https://www.sqlite.org/wal.html>
- `memmap2` crate：<https://docs.rs/memmap2>

访问日期：2026-10-08。
