# 通信 JSON 示例

以下 Named Pipe 示例由当前 `yivacy-ipc` Rust 编码器生成，并通过对应解码器往返验证。候选、词库和配置代数是示意数据；各块展示消息形状，不是需要依次执行的完整会话。

机器可读集合见 [机器可读示例集合](protocol-examples.json)，其中 `pipe_examples[].message` 是实际帧的 JSON 载荷。外层示例标签和方向用于说明。

## 帧格式

每个 Named Pipe 帧是 **4 字节大端长度 + UTF-8 JSON**。长度计算 JSON 的 UTF-8 字节数，载荷最大 65,536 字节。下方代码块省略二进制长度头；空白排版可以不同。

## 引擎通道

`\\.\pipe\YivacyIme.Engine` 由 server 监听。TSF 使用长连接，设置 UI 和工具也可直接连接；每条连接先发送 Hello 并等待 Hello 响应，再按一请求、一响应的顺序通信。引擎服务全局只保留一个活动 session；任一连接成功 Attach 后取得活动 session 的所有权，旧连接的输入会被拒绝。TSF 的每个 key-down 和 key-up（包括字母、编辑键、方向键和快捷键）都会同步发送 RouteKeyEvent；OnTestKeyDown 不做 IPC，只确保随后调用 OnKeyDown。`src/engine` 中的 `EngineSession` 根据阶段和映射决定消费或交还宿主、提交视图、模式切换或候选导航；server 只适配 IPC 请求与响应。key-up 不匹配 JSON 映射也不生成文本输出。候选排序仍由 RefreshCandidates 更新。

Attach 创建唯一活动 session 并返回当前状态。输入、编辑、刷新和提交按连接上的请求顺序作用于当前 session；候选提交还要通过当前候选可选状态与候选 ID 检查。没有活动组合时提交返回 `NoComposition`。UTF-16 数组 `[115,104,117]` 表示 `shu`，`[20070]` 表示 `书`。

Apply 的 generation 由 server 分配；成功后现有连接需要重新 Hello 并 Attach。Status 也用于存活探测。Detach 返回 Ack，Shutdown 的确认在进程退出前发送。

设置 UI 使用同一引擎通道管理用户词典。分页查询返回当前层的数据库总数和一页词条；每页最多 8 条，以适配 64 KiB 帧。永久层词条的 `frequency` 为 `null`，调频层返回实际频次。单条删除按层、编码和文本定位，清空请求可指定一层或两层；删除和清空成功返回 Ack。管理请求不需要 Attach。

### user-dictionary-page — UI -> server

```json
{
  "kind": "user_dictionary_page",
  "payload": {
    "layer": "permanent",
    "offset": 0,
    "page_size": 8
  }
}
```

### user-dictionary-page — server -> UI

```json
{
  "kind": "user_dictionary_page",
  "payload": {
    "layer": "permanent",
    "offset": 0,
    "total_count": 1,
    "entries": [
      { "code": "nihao", "text": "你好", "frequency": null }
    ]
  }
}
```

### user-dictionary-delete — UI -> server

```json
{
  "kind": "user_dictionary_delete",
  "payload": {
    "layer": "permanent",
    "code": "nihao",
    "text": "你好"
  }
}
```

### user-dictionary-clear — UI -> server

```json
{
  "kind": "user_dictionary_clear",
  "payload": { "scope": "all" }
}
```

RouteKeyEvent 的 stroke 保留虚拟键、扫描码、扩展键、重复状态、CapsLock、Unicode 和修饰键。`KeyDecision` 的 `consume` 会由 TSF 吃掉当前按键；`pass_through` 会把原按键交给宿主。若宿主需要接收文本键，而 session 正在组字，`src/engine` 先在结果中附带提交原始预编辑的 view；快捷键和 F1 等非文本键不会因此提交预编辑。候选导航通过 KeyEffect 交给现有候选 UI；TSF 只把 UI 已确认 navigation_id 的 viewport 发回引擎，用可见候选 ID 解析数字选词。候选窗口确认导航期间，TSF 按原顺序排队按键阶段，随后继续把事件交给引擎。

用户映射保存在数据目录的 `config.json`（`protocol_version: 1`）中的 `key_mappings`。每个映射将按键模式映射到 `insert_code`、`commit_text`、`commit_text_after_composition`、`alternate_text_after_composition`、`move_cursor`、编辑、提交、选词、候选导航、输入模式切换或 `pass_through`。模式可限定虚拟键、扫描码、扩展状态、Unicode、修饰键和输入模式；相互重叠的模式和超过 32 KiB 的映射集合会被拒绝。首次创建配置时，运行时会把 `RuntimeConfig::default()` 生成的默认值序列化到用户数据目录；默认映射为中文模式设置左/右方向键移动预编辑光标、上/下方向键切换候选，以及常用标点转换，包括不带 Shift 的引号键按次序交替输出中文弯单引号（先 `‘`，再 `’`），Shift+引号键按次序交替输出中文弯双引号（先 `“`，再 `”`），以及中文弯括号、书名号、方括号引号和逗号、句号、顿号、问号、感叹号、分号、冒号。字母输入和英文模式保持原样。设置页提供重置默认映射的按钮。文本映射会先提交当前候选，再输出映射文本；候选刷新或导航尚未完成时则保留原拼音再输出，避免丢失输入。设置页显示引擎当前加载的映射 JSON；修改文件或重置默认映射后重启引擎生效。

### hello — TSF/tool -> server

```json
{
  "kind": "hello",
  "payload": {
    "client_id": "tsf-2a-1"
  }
}
```

### settings-hello — UI -> server

```json
{
  "kind": "hello",
  "payload": {
    "client_id": "settings-ui"
  }
}
```

### hello — server -> client

```json
{
  "kind": "hello",
  "payload": {
    "started_ms": 1791799200000
  }
}
```

### attach — TSF -> server

```json
{
  "kind": "attach",
  "payload": {
  }
}
```

### attach-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "composing": false,
      "preedit_utf16": [],
      "cursor_utf16": 0,
      "commit_utf16": null,
      "end_composition": true,
      "candidates_selectable": true,
      "candidates": []
    }
  }
}
```

### input-key — TSF -> server

```json
{
  "kind": "input",
  "payload": {
    "action": {
      "type": "key",
      "virtual_key": 85,
      "scan_code": 0,
      "extended": false,
      "repeat": false,
      "caps_lock": false,
      "unicode": "u",
      "modifiers": 0
    }
  }
}
```

### edit-key — TSF -> server

```json
{
  "kind": "edit",
  "payload": {
    "action": {
      "type": "key",
      "virtual_key": 85,
      "scan_code": 0,
      "extended": false,
      "repeat": false,
      "caps_lock": false,
      "unicode": "u",
      "modifiers": 0
    }
  }
}
```

### route-key-down — TSF -> server

```json
{
  "kind": "route_key_event",
  "payload": {
    "stroke": {
      "virtual_key": 39,
      "scan_code": 0,
      "extended": false,
      "repeat": false,
      "caps_lock": false,
      "unicode": null,
      "modifiers": 0
    },
    "phase": "down",
    "context": {
      "input_mode": "chinese",
      "viewport": {
        "navigation_id": 4,
        "page_index": 1,
        "page_count": 2,
        "visible_ids": [2, 3],
        "selected_id": 2
      },
      "navigation_pending": false
    }
  }
}
```

### route-key-up — TSF -> server

```json
{
  "kind": "route_key_event",
  "payload": {
    "stroke": {
      "virtual_key": 39,
      "scan_code": 0,
      "extended": false,
      "repeat": false,
      "caps_lock": false,
      "unicode": null,
      "modifiers": 0
    },
    "phase": "up",
    "context": {
      "input_mode": "chinese",
      "viewport": {
        "navigation_id": 4,
        "page_index": 1,
        "page_count": 2,
        "visible_ids": [2, 3],
        "selected_id": 2
      },
      "navigation_pending": false
    }
  }
}
```

### reset-key-state — TSF -> server

key-up 路由失败时，TSF 发送此请求清理配对状态，同时保留活动组合。

```json
{
  "kind": "reset_key_state"
}
```

### key-decision-navigate — server -> TSF

```json
{
  "kind": "key_decision",
  "payload": {
    "disposition": "consume",
    "effect": {
      "type": "navigate",
      "nav": {
        "move": {
          "delta": 1
        }
      }
    },
    "view": null
  }
}
```

TSF 将该导航意图发给候选 UI，并等待带相同 `navigation_id` 的 viewport 确认后再用它解析后续按键。

### input-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "composing": true,
      "preedit_utf16": [
        122,
        104,
        111,
        110,
        103,
        103,
        117,
        111,
        114,
        101,
        110,
        109,
        105,
        110
      ],
      "cursor_utf16": 14,
      "commit_utf16": null,
      "end_composition": false,
      "candidates_selectable": true,
      "candidates": [
        {
          "id": 1,
          "ordinal": 1,
          "kind": "sentence",
          "text": "中国人民",
          "annotation": null
        },
        {
          "id": 2,
          "ordinal": 2,
          "kind": "sentence",
          "text": "中华文化",
          "annotation": null
        },
        {
          "id": 3,
          "ordinal": 3,
          "kind": "sentence",
          "text": "中国发展",
          "annotation": null
        },
        {
          "id": 4,
          "ordinal": 4,
          "kind": "word",
          "text": "中国",
          "annotation": null
        },
        {
          "id": 5,
          "ordinal": 5,
          "kind": "character",
          "text": "中",
          "annotation": null
        }
      ]
    }
  }
}
```

### edit-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "composing": true,
      "preedit_utf16": [
        115,
        104,
        117
      ],
      "cursor_utf16": 3,
      "commit_utf16": null,
      "end_composition": false,
      "candidates_selectable": false,
      "candidates": [
        {
          "id": 1,
          "ordinal": 1,
          "kind": "character",
          "text": "书",
          "annotation": null
        }
      ]
    }
  }
}
```

### refresh-candidates — TSF -> server

```json
{
  "kind": "refresh_candidates",
  "payload": {
    "refresh_id": 41
  }
}
```

### input-interrupt — TSF sideband -> server

This request uses a separate pipe connection, so the server can cancel a
matching refresh while the main engine connection is still waiting for its
response. The server uses the `src/engine` classifier and cancels only when the
key appends input under the active runtime mappings.

```json
{
  "kind": "input_interrupt",
  "payload": {
    "client_id": "tsf-2a-1",
    "refresh_id": 41,
    "stroke": {
      "virtual_key": 72,
      "scan_code": 0,
      "extended": false,
      "repeat": false,
      "caps_lock": false,
      "unicode": "h",
      "modifiers": 0
    },
    "input_mode": "chinese"
  }
}
```

### input-interrupt-result — server -> TSF sideband

```json
{
  "kind": "input_interrupt",
  "payload": {
    "appends_input": true,
    "cancellation_requested": true
  }
}
```

### refresh-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "composing": true,
      "preedit_utf16": [
        115,
        104,
        117
      ],
      "cursor_utf16": 3,
      "commit_utf16": null,
      "end_composition": false,
      "candidates_selectable": true,
      "candidates": [
        {
          "id": 1,
          "ordinal": 1,
          "kind": "character",
          "text": "书",
          "annotation": null
        }
      ]
    }
  }
}
```

### input-backspace — TSF -> server

```json
{
  "kind": "input",
  "payload": {
    "action": {
      "type": "backspace"
    }
  }
}
```

### input-delete — TSF -> server

```json
{
  "kind": "input",
  "payload": {
    "action": {
      "type": "delete"
    }
  }
}
```

### input-cancel — TSF -> server

```json
{
  "kind": "input",
  "payload": {
    "action": {
      "type": "cancel"
    }
  }
}
```

### input-commit — TSF -> server

```json
{
  "kind": "input",
  "payload": {
    "action": {
      "type": "commit"
    }
  }
}
```

### input-commit-candidate — TSF -> server

```json
{
  "kind": "input",
  "payload": {
    "action": {
      "type": "commit_candidate_id",
      "candidate_id": 1
    }
  }
}
```

### commit-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "composing": false,
      "preedit_utf16": [],
      "cursor_utf16": 0,
      "commit_utf16": [
        20070
      ],
      "end_composition": true,
      "candidates_selectable": true,
      "candidates": []
    }
  }
}
```

### detach — TSF -> server

```json
{
  "kind": "detach"
}
```

### ack — server -> client

```json
{
  "kind": "ack"
}
```

### apply — UI -> server

```json
{
  "kind": "apply",
  "payload": {
    "dictionary_ids": [],
    "default_dictionary_enabled": true,
    "learning_enabled": true,
    "max_correction_edits": 1,
    "key_mappings": [],
    "log_level": "warn"
  }
}
```

### applied — server -> client

```json
{
  "kind": "applied",
  "payload": {
    "generation": 8
  }
}
```

### status — TSF/UI/tool -> server

```json
{
  "kind": "status"
}
```

### status — server -> client

```json
{
  "kind": "status",
  "payload": {
    "status": {
        "engine_commit": "abcdef0",
      "started_ms": 1791799200000,
      "config_generation": 7,
      "learning_available": true,
      "learning_accepted": 12,
      "learning_persisted": 11,
      "learning_pending": 1,
      "pack_id": "example",
      "dictionary_size": 2,
      "session_count": 1,
        "clients": [
        {
          "client_id": "tsf-2a-1"
        }
        ]
    }
  }
}
```

### error-hello-required — server -> client

```json
{
  "kind": "error",
  "payload": {
    "code": 3003
  }
}
```

### shutdown — tool -> server

```json
{
  "kind": "shutdown"
}
```

### shutdown — server -> client

```json
{
  "kind": "shutdown"
}
```

## 候选通道

`\\.\pipe\YivacyIme.Ui` 由单实例 UI 监听，每个 TSF text service 主动连接。UI Hello 没有单独回复，随后直接交换 Candidate 消息。

Snapshot 的 visible 允许显示或要求隐藏；候选为空时窗口保持隐藏，非空候选在前端完成分页和尺寸同步后才显示。selectable 表示当前候选是否对应最新预编辑。每项的 `kind` 标识整句、词或字；列表按此顺序排列。完整拼音码直接命中的多字词条归入“词”组，不计入拼句上限；拼句组中的全跨度多字候选（例如由多个词条组合的结果）最多 3 项，其后显示词和字候选。文本只有一个 Unicode 字符的候选始终标为字，即使它覆盖全部剩余输入。防抖期间保留旧候选供查看，但窗口禁用点击，UI 路由、TSF 和引擎也拒绝不在当前可选列表中的候选 ID。UI 将 Action 和 Viewport 发送给当前快照来源连接；`candidates` 是完整结果，`visible_ids` 是当前页。有效连接上的迟到取消或导航操作作用于当前状态，快照按连接到达顺序应用。

每份 Snapshot 的初始 viewport 使用 `navigation_id=0`。TSF 给导航分配递增的 `navigation_id`，viewport 回传最后应用的编号。TSF 暂存导航之后的按键，直到匹配 `navigation_id` 的报告到达；旧编号报告不能恢复旧页缓存。即使导航被页边界夹住，UI 也必须报告其编号。等待超过 500 ms 时，下一次键回调将结束组合并保留原始预编辑及暂存的输入文本。

导航枚举的 JSON 形状是 `{"move":{"delta":1}}` 或 `{"page":{"delta":1}}`；SettingsOpen 只触发设置窗口显示。

### hello — TSF -> UI

```json
{
  "channel": "hello",
  "payload": {
    "client_id": "tsf-2a-1"
  }
}
```

### snapshot — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "snapshot",
    "snapshot": {
      "visible": true,
      "selectable": true,
      "anchor": {
        "left": 240,
        "top": 180,
        "right": 280,
        "bottom": 210
      },
      "candidates": [
        {
          "id": 1,
          "ordinal": 1,
          "kind": "character",
          "text": "书",
          "annotation": null
        }
      ]
    }
  }
}
```

### hidden-snapshot — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "snapshot",
    "snapshot": {
      "visible": false,
      "selectable": false,
      "anchor": {
        "left": 0,
        "top": 0,
        "right": 0,
        "bottom": 0
      },
      "candidates": []
    }
  }
}
```

### pending-snapshot — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "snapshot",
    "snapshot": {
      "visible": true,
      "selectable": false,
      "anchor": {
        "left": 240,
        "top": 180,
        "right": 280,
        "bottom": 210
      },
      "candidates": [
        {
          "id": 1,
          "ordinal": 1,
          "kind": "character",
          "text": "书",
          "annotation": null
        }
      ]
    }
  }
}
```

### intent-move — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "intent",
    "intent": {
      "navigation_id": 1,
      "nav": {
        "move": {
          "delta": 1
        }
      }
    }
  }
}
```

### intent-page — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "intent",
    "intent": {
      "navigation_id": 1,
      "nav": {
        "page": {
          "delta": 1
        }
      }
    }
  }
}
```

### settings-open — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "settings_open"
  }
}
```

### action-select — UI -> owning TSF

```json
{
  "channel": "candidate",
  "payload": {
    "type": "action",
    "action": {
      "type": "select",
      "candidate_id": 1
    }
  }
}
```

### action-cancel — UI -> owning TSF

```json
{
  "channel": "candidate",
  "payload": {
    "type": "action",
    "action": {
      "type": "cancel"
    }
  }
}
```

### viewport — UI -> owning TSF

```json
{
  "channel": "candidate",
  "payload": {
    "type": "viewport",
    "viewport": {
      "navigation_id": 1,
      "page_index": 0,
      "page_count": 1,
      "visible_ids": [
        1
      ],
      "selected_id": 1
    }
  }
}
```

## WebView 与 Rust

这一层使用 Tauri 的 `invoke(command, arguments)` 和命名事件。下面是应用命令的参数/返回值或事件 payload；Tauri 负责自己的传输封装。候选快照、导航、操作和 viewport 按接收顺序处理，并沿当前候选窗口连接路由至其来源 TSF。
### settings_get_state — WebView invoke -> Rust

参数为空，成功返回完整 `SettingsState`。Octagram 模型在 `octagram_models` 中单独列出；`enabled` 至多有一个为 true。`user_dictionary_counts` 来自引擎数据库；引擎服务不可用时该字段为 `null`，设置页据此显示不可用状态且不启动服务。

```json
{
  "default_dictionary_enabled": true,
  "learning_enabled": true,
  "max_correction_edits": 1,
  "candidate_preference": "balanced",
  "user_context_weight_percent": 20,
  "boundary_penalty_units": 32,
  "data_dir": "C:\\Users\\example\\AppData\\Local\\YivacyIME",
  "log_level": "warn",
  "dictionaries": [],
  "octagram_models": [
    {
      "id": "import-1",
      "name": "基础搭配",
      "bytes": 2048,
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "enabled": true
    }
  ],
  "user_dictionary_counts": {
    "frequency_count": 7,
    "permanent_count": 1
  },
  "key_mapping_json": "[\\n  {\\n    \\\"key\\\": {\\n      \\\"virtual_key\\\": 124,\\n      \\\"scan_code\\\": null,\\n      \\\"extended\\\": null,\\n      \\\"unicode\\\": null,\\n      \\\"modifiers\\\": 0,\\n      \\\"input_mode\\\": \\\"chinese\\\"\\n    },\\n    \\\"output\\\": {\\n      \\\"type\\\": \\\"insert_code\\\",\\n      \\\"text\\\": \\\"shu\\\"\\n    }\\n  }\\n]"
}
```

### settings_get_user_dictionary_page — WebView invoke -> Rust

设置页按层和偏移读取数据库分页；每页最多 8 条。返回结构与引擎分页响应相同。

```json
{
  "layer": "permanent",
  "offset": 0,
  "pageSize": 8
}
```

```json
{
  "layer": "permanent",
  "offset": 0,
  "total_count": 1,
  "entries": [
    { "code": "nihao", "text": "你好", "frequency": null }
  ]
}
```

### settings_delete_user_entry — WebView invoke -> Rust

```json
{
  "layer": "permanent",
  "code": "nihao",
  "text": "你好"
}
```

### settings_reset_user_data — WebView invoke -> Rust

`scope` 可以是 `frequency`、`permanent` 或 `all`。

```json
{
  "scope": "all"
}
```

### runtime-config-v1 — data directory `config.json`

```json
{
  "protocol_version": 1,
  "generation": 8,
  "dictionary_ids": [],
  "octagram_model_id": null,
  "default_dictionary_enabled": true,
  "learning_enabled": true,
  "max_correction_edits": 1,
  "candidate_preference": "balanced",
  "user_context_weight_percent": 20,
  "boundary_penalty_units": 32,
  "log_level": "warn",
  "key_mappings": [
    {
      "key": {
        "virtual_key": 124,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "insert_code",
        "text": "shu"
      }
    },
    {
      "key": {
        "virtual_key": 123,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "commit_text",
        "text": "直接文本"
      }
    },
    {
      "key": {
        "virtual_key": 37,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "move_cursor",
        "delta": -1
      }
    },
    {
      "key": {
        "virtual_key": 39,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "move_cursor",
        "delta": 1
      }
    },
    {
      "key": {
        "virtual_key": 38,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "navigate",
        "nav": {
          "move": {
            "delta": -1
          }
        }
      }
    },
    {
      "key": {
        "virtual_key": 40,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "navigate",
        "nav": {
          "move": {
            "delta": 1
          }
        }
      }
    },
    {
      "key": {
        "virtual_key": 188,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "commit_text_after_composition",
        "text": "，"
      }
    },
    {
      "key": {
        "virtual_key": 222,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 0,
        "input_mode": "chinese"
      },
      "output": {
        "type": "alternate_text_after_composition",
        "first": "‘",
        "second": "’"
      }
    },
    {
      "key": {
        "virtual_key": 222,
        "scan_code": null,
        "extended": null,
        "unicode": null,
        "modifiers": 1,
        "input_mode": "chinese"
      },
      "output": {
        "type": "alternate_text_after_composition",
        "first": "“",
        "second": "”"
      }
    }
  ]
}
```

### settings_import_octagram_model — WebView invoke -> Rust

```json
{
  "path": "C:\\Models\\basic.gram"
}
```

成功返回完整 `SettingsState`，新模型作为唯一活动模型，并记录名称、字节数和 SHA-256。

### settings_set_octagram_model_enabled — WebView invoke -> Rust

```json
{
  "id": "import-1",
  "enabled": true
}
```

成功返回完整 `SettingsState`；启用其他模型会切换活动模型，停用活动模型会清空选择。

### settings_remove_octagram_model — WebView invoke -> Rust

```json
{
  "id": "import-1"
}
```

成功返回完整 `SettingsState`；移除活动模型会清空选择。若引擎正在运行，Rust 会先暂停引擎释放 mmap，再删除文件并恢复引擎。

### settings_restart_engine — WebView invoke -> Rust

参数：

```json
{
  "request": {
    "dictionary_ids": [],
    "default_dictionary_enabled": true,
    "learning_enabled": true,
    "max_correction_edits": 1,
    "candidate_preference": "balanced",
    "user_context_weight_percent": 20,
    "boundary_penalty_units": 32,
    "log_level": "warn",
    "octagram_model_id": "import-1"
  }
}
```

成功返回：

```json
{
  "engine_commit": "abcdef0",
  "started_ms": 1791799200000,
  "config_generation": 8,
  "learning_available": true,
  "learning_accepted": 12,
  "learning_persisted": 11,
  "learning_pending": 1,
  "pack_id": null,
  "dictionary_size": 123,
  "session_count": 0,
  "clients": []
}
```

### settings_set_decode_preferences — WebView invoke -> Rust

```json
{
  "candidatePreference": "sentence_first",
  "userContextWeightPercent": 20,
  "boundaryPenaltyUnits": 32
}
```

成功返回完整 `SettingsState`；设置写入本地 `config.json`，重启引擎后生效。

### candidate_window_limits — WebView invoke -> Rust

参数为当前快照锚点。返回锚点所在显示器工作区允许的最大窗口尺寸，单位为 CSS 像素；无效锚点依次使用光标所在显示器和主显示器。

```json
{
  "anchor": {
    "left": 320,
    "top": 240,
    "right": 360,
    "bottom": 272
  }
}
```

```json
{
  "maxWindowWidth": 1280,
  "maxWindowHeight": 800
}
```

### candidate_content_size — WebView invoke -> Rust

前端完成非空候选页布局后，请求窗口尺寸并提交对应完整快照。Rust 只接受与当前快照完全一致、可见且候选非空的请求，随后使用快照锚点的工作区限制尺寸、重新定位并显示窗口。前端在确认应用后启动首次入场动画；普通内容更新沿用已显示的窗口。

```json
{
  "snapshot": {
    "visible": true,
    "selectable": true,
    "anchor": {
      "left": 320,
      "top": 240,
      "right": 360,
      "bottom": 272
    },
    "candidates": [
      {
        "id": 1,
        "ordinal": 1,
        "kind": "sentence",
        "text": "你好",
        "annotation": null
      }
    ]
  },
  "width": 520,
  "height": 92
}
```

实际应用尺寸并显示窗口后返回 `true`；快照已过期、隐藏、为空或已清除时返回 `false`，不改变窗口。

### candidate_action — WebView invoke -> Rust

参数：

```json
{
  "action": {
    "type": "select",
    "candidate_id": 1
  }
}
```

成功返回：

```json
null
```

### candidate_viewport — WebView invoke -> Rust

参数：

```json
{
  "viewport": {
    "navigation_id": 1,
    "page_index": 0,
    "page_count": 1,
    "visible_ids": [
      1
    ],
    "selected_id": 1
  }
}
```

成功返回：

```json
null
```

### candidate-snapshot — Rust event -> WebView

事件 payload：

```json
{
  "visible": true,
  "selectable": true,
  "anchor": {
    "left": 240,
    "top": 180,
    "right": 280,
    "bottom": 210
  },
  "candidates": [
    {
      "id": 1,
      "ordinal": 1,
      "kind": "character",
      "text": "书",
      "annotation": null
    }
  ]
}
```

### candidate-intent — Rust event -> WebView

事件 payload：

```json
{
  "navigation_id": 1,
  "nav": {
    "move": {
      "delta": 1
    }
  }
}
```

## 契约与处理入口

- [引擎消息](../../../../src/shared/ipc/src/engine.rs)与 [engine host](../../../../src/server/src/engine_host/backend.rs)。

- [UI 包装](../../../../src/shared/ipc/src/ui.rs)、[候选消息](../../../../src/shared/ipc/src/candidate.rs)与 [UI 路由](../../../../src/ui/src-tauri/src/candidate_pipe.rs)。

- [公共帧收发](../../../../src/shared/winpipe/src/lib.rs)与 [Tauri 命令](../../../../src/ui/src-tauri/src/main.rs)。
