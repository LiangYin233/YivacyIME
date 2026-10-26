# 引擎参数配置

引擎在启动时读取数据目录中的 `engine.json`。修改后使用设置页的“重启引擎”使参数生效。数据目录沿用 `YIVACY_DATA_DIR` / `LOCALAPPDATA/YivacyIME` 规则。

首次运行生成完整默认配置。省略的字段采用默认值；未知字段、错误类型及无效值报告字段路径。重启入口先校验，再停止当前引擎；无效文件保持原样。

## 文件分工

| 文件 | 内容 |
|---|---|
| `engine.json` | 学习开关、纠错次数、上下文权重、分词惩罚及高级参数 |
| `config.json` | 词库、默认词库开关、Octagram 模型选择、日志级别、键位映射、协议值及配置代次 |
| `ui.json` | 候选窗口外观与动画 |

完整默认示例在 `assets/config/engine.default.json`。只调整少量参数时可以省略其他字段：

```json
{
  "max_correction_edits": 1,
  "decoder": { "beam_width": 64 },
  "learning": { "half_life_events": 2880 }
}
```

服务端提供只读校验和默认值输出；以下命令不创建配置或数据库：

```powershell
.\artifacts\yivacy-server.exe --validate-engine-config "$env:LOCALAPPDATA\YivacyIME\engine.json"
.\artifacts\yivacy-server.exe --print-default-engine-config
```

## 参数

带 `_q16` 的值使用引擎整数评分单位，不是概率。百分比使用 0–100 百分比；时间使用毫秒；数量使用条目、路径或搜索状态数。整数还受其 Rust 类型的表示范围约束。

### 根字段

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `learning_enabled` | `true` | true / false | 本地学习开关 |
| `max_correction_edits` | `1` | 0..pinyin.correction_edit_limit | 每次输入允许的纠错次数 |
| `user_context_weight_percent` | `20` | 0..ranking.max_user_context_weight_percent | 用户上下文贡献百分比 |
| `boundary_penalty_units` | `32` | 0..ranking.max_boundary_penalty_units | 新增词边界的惩罚单位数 |

### pinyin

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `max_code_length` | `64` | 1..256；预编辑仍受固定 UTF-16 上限约束 | 输入编码长度，按 Unicode 标量计数 |
| `correction_edit_limit` | `2` | 0..255 | 纠错次数上限 |
| `abbreviations` | `内置规则表（2 项）` | ASCII 小写规则；目标引用固定合法音节；空数组关闭该类规则 | 缩写规则：first_letter 或 initial_prefixes（prefixes 数组） |
| `keyboard_rows` | `内置规则表（3 项）` | ASCII 小写规则；目标引用固定合法音节；空数组关闭该类规则 | 键盘行顺序；每行左右相邻字母可以互相纠错 |
| `deduplicate_letters` | `"i"` | ASCII 小写字母，可为空 | 允许去除连续重复的字母 |
| `final_spelling_derivations` | `内置规则表（26 项）` | ASCII 小写规则；目标引用固定合法音节；空数组关闭该类规则 | 韵母推导：initials、canonical_suffix、misspellings |
| `initial_spelling_derivations` | `内置规则表（3 项）` | ASCII 小写规则；目标引用固定合法音节；空数组关闭该类规则 | 声母推导：typed_initial、canonical_initial、finals |
| `missing_vowel_derivations` | `内置规则表（1 项）` | ASCII 小写规则；目标引用固定合法音节；空数组关闭该类规则 | 缺失元音推导：initials、misspelled_final、canonical_finals |

### decoder

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `max_segment_edges` | `256` | 正整数 | 分词图边数预算 |
| `max_edge_entries` | `16` | 正整数 | 每条解码边保留的词条数 |
| `max_prefix_entries` | `16` | 正整数 | 前缀或缩写召回的候选预算 |
| `max_prefix_codes` | `64` | 正整数 | 前缀召回的编码数量 |
| `max_word_candidates` | `32` | 正整数 | 普通词语候选预算；单字候选另行保留 |
| `max_correction_candidates` | `8` | 非负整数 | 纠错候选预算 |
| `max_abbreviation_codes` | `64` | 正整数 | 缩写召回的编码数量 |
| `max_spelling_states` | `4096` | 正整数 | 缩写查询状态预算 |
| `max_pinyin_graph_states_per_start` | `4096` | 正整数 | 拼音图每个起点的搜索状态预算 |
| `max_pinyin_code_matches` | `4096` | 正整数 | 拼音图匹配的词库编码预算 |
| `max_learned_words_per_search` | `256` | 正整数 | 每次刷新搜索的学习词预算 |
| `paths_per_context` | `2` | 正整数 | 同一历史上下文保留的路径数 |
| `beam_width` | `48` | 正整数 | 每个输入位置保留的 Beam 路径数 |
| `prune_batch_multiplier` | `2` | 正整数 | 临时路径达到 Beam 宽度的该倍数时触发裁剪 |
| `prune_batch_minimum` | `32` | 正整数 | 触发批量裁剪的最小临时路径数 |
| `learned_matches_per_start` | `1` | 正整数 | 一个学习词每个起点保留的匹配数 |

### ranking

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `correction_edit_penalty_q16` | `34087` | 非负整数 | 每个纠错音节的评分惩罚 |
| `spelling_abbreviation_penalty_q16` | `2048` | 非负整数 | 每个缩写音节的惩罚 |
| `spelling_omission_penalty_q16` | `4096` | 非负整数 | 严格音节前缀每个缺失字母的惩罚 |
| `partial_prefix_penalty_q16` | `4096` | 非负整数 | 未完成前缀的基本惩罚 |
| `prefix_completion_penalty_per_letter_q16` | `256` | 非负整数 | 字面编码补全时每个缺失字母的惩罚 |
| `complete_code_extension_penalty_q16` | `65536` | 非负整数 | 已有完整编码时继续补全的附加惩罚 |
| `segment_boundary_q16_per_unit` | `1024` | 正整数 | 每个分词惩罚单位对应的评分值 |
| `length_bonus_per_character_q16` | `2048` | 非负整数 | 超出首字后每字的奖励 |
| `length_bonus_character_limit` | `8` | 非负整数 | 词长奖励及多音节折扣计算的额外字数上限 |
| `q16_score_unit` | `4096` | 非负整数 | 词频 log2 概率的评分系数 |
| `zero_weight_mass_ratio` | `0.5` | 有限正数 | 零权重词条平滑质量相对于最小正权重的比例 |
| `unknown_context_penalty_q16` | `-196608` | i32 有符号整数 | 分词边缺少词频评分时的评分值 |
| `multi_syllable_length_discount_q16` | `4096` | 非负整数 | 多音节查询每个额外字的折扣 |
| `incomplete_code_penalty_q16` | `131072` | 非负整数 | 每个未覆盖输入字符的惩罚 |
| `raw_segment_penalty_q16` | `65536` | 非负整数 | 原始输入回显分词边的惩罚 |
| `max_user_context_weight_percent` | `50` | 0..100 | 用户上下文贡献百分比的上限 |
| `max_boundary_penalty_units` | `64` | 0..255 | 分词惩罚单位数的上限 |

### octagram

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `q16_per_score_point` | `2048.0` | 有限非负数 | Octagram 模型评分转换到引擎评分的系数 |
| `collocation_penalty` | `-12.0` | 有限浮点数 | 强搭配或完整查询的模型惩罚 |
| `non_collocation_penalty` | `-12.0` | 有限浮点数 | 缺少搭配时的模型评分 |
| `weak_collocation_penalty` | `-24.0` | 有限浮点数 | 较短搭配的模型惩罚 |
| `rear_penalty` | `-18.0` | 有限浮点数 | 句尾匹配的模型惩罚 |
| `collocation_min_length` | `3` | 正整数 | 强搭配判定的合计字符数 |

### learning

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `count_limit` | `1000000` | 正整数 | 学习频次与有效计数上限 |
| `max_context_entries` | `65536` | 1..=i64::MAX | 分别限制 unigram 和 bigram 上下文条目数 |
| `half_life_events` | `1440.0` | 有限正数 | 半衰期，单位为后续学习事件数 |
| `context_q16_per_log2_point` | `4096.0` | 有限非负数 | 学习偏好及上下文 log2 评分的系数 |
| `default_selection_weight` | `1.0` | 有限非负数 | 未改变默认选择时的观测权重 |
| `changed_default_selection_weight` | `2.0` | 有限非负数 | 改变默认选择时的观测权重 |
| `permanent_preference_q16` | `4096` | 非负整数 | 固定词条最少获得的偏好评分 |
| `context_smoothing` | `1.0` | 有限正数 | 上下文概率的加法平滑量 |
| `max_pending_events` | `8192` | 正整数 | 待持久化学习事件的队列容量 |
| `event_publication_batch` | `128` | 正整数，且不超过 max_pending_events | 一次发布到内存快照的最大事件数 |
| `sqlite_busy_timeout_ms` | `100` | 0..=2147483647 | SQLite 锁等待时间，毫秒 |
| `retry_initial_ms` | `20` | 正整数 | 首次写入重试间隔，毫秒 |
| `retry_max_ms` | `1000` | 正整数，且不小于 retry_initial_ms | 写入重试间隔上限，毫秒 |
| `retry_multiplier` | `2` | 正整数 | 写入失败后的重试间隔倍率 |

### cache

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `max_beam_ranks` | `1024` | 非负整数；0 关闭缓存 | 单个解码位置的 Beam 排序缓存容量 |
| `max_user_bucket_rows` | `65536` | 非负整数；0 关闭缓存 | 单个解码位置的用户词桶评分缓存行数 |
| `max_beam_user_scores` | `16384` | 非负整数；0 关闭缓存 | 每次 Beam 解码的用户评分缓存容量 |
| `max_correction_scores` | `8192` | 非负整数；0 关闭缓存 | Octagram 评分及上下文缓存各自的容量 |

### server

| 参数 | 默认值 | 范围 | 作用 |
|---|---|---|---|
| `host_reply_timeout_ms` | `10000` | 正整数 | 等待引擎线程回复的时间，毫秒 |
| `accept_retry_ms` | `100` | 正整数 | 监听失败后的重试间隔，毫秒 |
| `frame_timeout_ms` | `30000` | 正整数 | 接收完整请求帧的时间预算，毫秒 |
| `write_timeout_ms` | `1000` | 正整数 | 发送完整回复帧的时间预算，毫秒 |
| `shutdown_ack_timeout_ms` | `2000` | 正整数 | 关机前等待关机回复写出的时间，毫秒 |

## 生效与数据

每个引擎持有独立、不可变的参数快照。拼音索引、候选查询、缓存和学习线程沿用该快照，编辑文件后在重启时切换。

设置页继续编辑四个常用参数，保存时保留高级参数。恢复应用数据会恢复三份配置的默认值。原有 Named Pipe Apply 请求继续支持其既有字段；新增参数在重启后生效。

学习参数同时用于内存 overlay 和 SQLite。修改计数或上下文容量后，按新参数加载活动快照并处理后续事件。数据库结构及导出结构保持现有格式。

合法音节、u/v 规范化、导入过滤、词库编码及模型文件布局由固定规则定义。已经生成的 `.yvp` 文件继续使用原编码。TSF 和 UI 自身的参数沿用原有配置。

本次升级将旧 `config.json` 的四个算法与学习字段一次性移到 `engine.json`，其他字段和键位映射保留在原文件。程序读取新布局。
