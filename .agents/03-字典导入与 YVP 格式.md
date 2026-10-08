# Yivacy IME：字典导入与 YVP 格式

`.yvp` 是运行时唯一读取的词典包。导入器在构建期解析 Rime 字表或其他受支持的 TSV/JSONL 数据，输出可复现、可校验、可回滚的只读包。运行时不解析 YAML。

## 1. 导入流水线

```text
discover -> parse metadata -> parse rows -> normalize
         -> validate -> deduplicate -> assign ids
         -> build index/model -> write sections -> verify -> publish
```

每一步都产生日志和计数：读取文件数、有效行、警告、错误、重复项、丢弃项、最终词条数和模型计数。默认遇到错误行继续扫描，最后以非零退出码结束；`--strict` 把可恢复 warning 也提升为失败。

## 2. 支持的 Rime 数据子集

支持：

- YAML 文档头部的 `name`、`version`、`sort`、`columns`、`use_preset_vocabulary` 等已列入白名单的元数据。
- `columns` 指定的列名和顺序；文本、编码、权重列可以位于任意位置。
- 空行、注释、空白分隔或制表符分隔的词条行、Unicode 文本和重复词条。
- 目录输入的确定性遍历、显式优先级和 source path 记录。

明确拒绝或报告：`__include`、patch、Lua、schema、`speller/algebra`、第三方插件和二进制 userdb。未知顶层节点默认 warning，若影响词条语义则 error；不能静默当作兼容。

解析器必须使用 YAML 结构化库，禁止用正则抽 YAML。设置别名、锚点、深层嵌套、超长标量和重复 key 都有深度、大小和数量上限。

## 3. 规范化和字段语义

单行先形成中间值：

```text
RawEntry {
  text: String,
  code: String,
  weight: Option<Decimal>,
  source_file: Path,
  source_line: u32,
  source_order: u64,
}
```

规范化规则：

1. 去除字段外部空白；文本内部空白按 profile 的 `preserve_spaces` 决定。
2. 文本必须非空且不超过 256 个 Unicode scalar；code 必须符合 profile alphabet 和最大长度。
3. 权重接受整数或有限小数，拒绝 NaN、无穷、负数和超出 `i64` 的值。
4. 无权重时按文件顺序生成稳定默认值；默认值只用于排序，不能伪装成原始词频。
5. 原始权重转换为有界 Q16 `base_weight`，转换规则和输入范围写入 manifest。
6. 文本、code 使用 NFC 规范化；是否区分大小写由 profile 决定，不能由导入器猜测。

## 4. 重复项和优先级

重复键默认为 `(profile_id, code, text)`。合并策略显式设置为 `sum`、`max` 或 `first`，默认 `max`；优先级高的 source 在同分时胜出。相同文本不同 code 保留为不同路径，供反查和 profile 切换使用。

所有丢弃和合并都写入报告：文件、行号、原始字段、最终 action 和原因。报告可以是人类可读文本，也可以是稳定排序的 JSON：

```json
{
  "kind": "duplicate",
  "file": "luna.dict.yaml",
  "line": 218,
  "action": "merged_max",
  "key_hash": "..."
}
```

默认报告不写完整词文本；使用 `--include-text` 导出时给出隐私提示。

## 5. Profile 校验

导入命令必须明确指定 `--profile`，或从包头部的受信 manifest 读取。导入器检查：

- code 字符是否在 alphabet 中；
- 分段方式是否能解释至少一个 code；
- 最大长度、分隔符、模糊规则是否相互矛盾；
- candidate page size 和模型上限是否在运行时支持范围内。

字典不携带完整 Rime schema 时，不尝试从词条反推按键规则。无法映射的 code 进入错误报告，不生成“猜测 profile”。

## 6. YVP 二进制布局

所有整数小端序，section 按 8 字节对齐。文件由固定头、section table 和数据区组成：

```text
Header (64 bytes)
  magic[4] = "YVP1"
  format_version:u16
  header_size:u16
  flags:u32
  profile_id_hash:u64
  source_manifest_hash[32]
  section_count:u16
  reserved[10]

SectionTable[section_count]
  kind:u16, version:u16, offset:u64, length:u64,
  item_count:u64, checksum:u32, flags:u32

Sections
  Profile / CodeIndex / Entries / NGram / Optional
```

约束：

- 所有 `offset + length` 必须在文件范围内且不溢出；section 不能重叠。
- 必需 section 缺失、版本不支持、checksum 不匹配或 manifest hash 不一致时拒绝加载。
- 未知可选 section 跳过；未知必需 section 返回 `UnsupportedPack`。
- `Entries` 中的字符串引用只能指向该 section 内的合法 UTF-8 边界；加载器不信任 `item_count`。
- 构建器先写临时 `.yvp.tmp`，重新打开并完整校验后再原子替换目标文件。

索引可以使用 FST 或双数组 Trie，但 `CodeIndex` 的外部契约固定为 code 到连续 entry range；替换实现不需要升级 pack 格式时不改版本。

## 7. manifest 和可复现构建

每个包附带同名 `.manifest.json`，记录：

```text
format_version
profile_id / profile_hash
source_files: [{relative_path, sha256, size}]
importer_version
normalization_rules
dedupe_policy
model_parameters
entry_count / code_count / ngram_count
build_timestamp_bucket
```

构建时间只保留到日或由 `SOURCE_DATE_EPOCH` 固定，避免相同输入生成不同 hash。构建日志记录工具版本和命令行，但不记录用户目录绝对路径。

## 8. CLI 契约

```text
yivacy dict check <path> [--profile <id>] [--strict] [--report <file>]
yivacy dict import-rime <path> --profile <id> --out <pack.yvp>
yivacy pack inspect <pack.yvp> [--json]
yivacy pack verify <pack.yvp> [--source <manifest>]
yivacy user import <file> --format tsv|jsonl --profile <id> [--dry-run]
```

退出码固定为：

| code | 语义 |
| ---: | --- |
| 0 | 成功，无错误 |
| 2 | 参数或 profile 错误 |
| 3 | 输入格式或校验错误 |
| 4 | 输出写入、权限或磁盘错误 |
| 5 | 包校验或版本错误 |
| 10 | 内部错误，必须带 request id |

`check` 不写 pack；`import-rime` 失败时不覆盖已有目标包；`inspect` 默认只输出统计和 hash 前缀，`--json` 字段稳定后才纳入脚本接口。

## 9. 加载、升级和回滚

运行时按 manifest 选择 profile 匹配的最新包，校验失败回退到上一份已验证包。加载成功后记录 pack hash、格式版本和加载耗时，不记录源文件文本。升级包和用户数据库分开迁移；包回滚不回滚用户学习，profile id 变化则使用新的用户命名空间。

## 10. 词典许可和来源

导入目录保留 source path、许可证标识和 hash；发布包必须能从 manifest 追溯到来源文件与许可证文件。无法确认再分发许可的词典只能用于本地开发，不能进入安装包。许可证文本不嵌入运行时日志。

