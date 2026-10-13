# 通信 JSON 示例

以下 Named Pipe 示例由当前 `yivacy-ipc` Rust 编码器生成，并通过对应解码器往返验证。候选、词库、时间戳和配置代数是示意数据；各块展示消息形状，不是需要依次执行的完整会话。

机器可读集合见 [机器可读示例集合](protocol-examples.json)，其中 `pipe_examples[].message` 是实际帧的 JSON 载荷。外层示例标签和方向用于说明。

## 帧格式

每个 Named Pipe 帧是 **4 字节大端长度 + UTF-8 JSON**。长度计算 JSON 的 UTF-8 字节数，载荷最大 65,536 字节。下方代码块省略二进制长度头；空白排版可以不同。

## 引擎通道

`\\.\pipe\YivacyIme.Engine.v5` 由 server 监听。TSF 使用长连接，设置 UI 和工具也可直接连接；每条连接先发送 Hello 并等待 Hello 响应，再按一请求、一响应的顺序通信。引擎服务全局只保留一个活动 session；任一连接成功 Attach 后取得活动 session 的所有权，旧连接的输入会被拒绝。TSF 用 Edit 即时更新预编辑但保留旧候选，停键后再用 RefreshCandidates 排序最新候选。

Attach 创建唯一活动 session，并返回 revision=0 的 Update。Input 的 revision 必须对应上一份 Update；编辑或提交成功后收到新的 Update。Revision 用于拒绝基于旧状态的延迟输入。UTF-16 数组 `[115,104,117]` 表示 `shu`，`[20070]` 表示 `书`。

Apply 的 generation 由 server 分配；成功后现有连接需要重新 Hello 并 Attach。Status 也用于存活探测。Detach 返回 Ack，Shutdown 的确认在进程退出前发送。

### hello — TSF/tool -> server

```json
{
  "kind": "hello",
  "payload": {
    "protocol_version": 5,
    "client_id": "tsf-2a-1",
    "client_build": "0.1.0"
  }
}
```

### settings-hello — UI -> server

```json
{
  "kind": "hello",
  "payload": {
    "protocol_version": 5,
    "client_id": "settings-ui",
    "client_build": "0.1.0"
  }
}
```

### hello — server -> client

```json
{
  "kind": "hello",
  "payload": {
    "protocol_version": 5,
    "engine_build": "0.1.0",
    "started_ms": 1791799200000
  }
}
```

### attach — TSF -> server

```json
{
  "kind": "attach",
  "payload": {
    "profile_id": "pinyin"
  }
}
```

### attach-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "revision": 0,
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
    "revision": 2,
    "action": {
      "type": "key",
      "virtual_key": 85,
      "unicode": "u",
      "modifiers": 0,
      "timestamp_ms": 12345
    }
  }
}
```

### edit-key — TSF -> server

```json
{
  "kind": "edit",
  "payload": {
    "revision": 3,
    "action": {
      "type": "key",
      "virtual_key": 85,
      "unicode": "u",
      "modifiers": 0,
      "timestamp_ms": 12345
    }
  }
}
```

### input-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "revision": 3,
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
          "text": "书",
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
      "revision": 4,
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
    "revision": 4
  }
}
```

### refresh-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "view": {
      "revision": 5,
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
    "revision": 3,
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
    "revision": 3,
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
    "revision": 3,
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
    "revision": 3,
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
    "revision": 3,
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
      "revision": 4,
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
    "profile_id": "pinyin",
    "dictionary_ids": [],
    "learning_enabled": true,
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
      "engine_build": "0.1.0",
      "started_ms": 1791799200000,
      "protocol_version": 5,
      "config_generation": 7,
      "profile_id": "pinyin",
      "pack_id": "example",
      "dictionary_size": 2,
      "session_count": 1,
      "clients": [
        {
          "client_id": "tsf-2a-1",
          "client_build": "0.1.0"
        }
      ]
    }
  }
}
```

### error-stale-revision — server -> client

```json
{
  "kind": "error",
  "payload": {
    "code": 2001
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

`\\.\pipe\YivacyIme.Ui.v5` 由单实例 UI 监听，每个 TSF text service 主动连接。UI Hello 没有单独回复，随后直接交换 Candidate 消息。

Snapshot 的 visible 控制显示和隐藏，selectable 表示当前候选是否对应最新预编辑。防抖期间保留旧候选供查看，但窗口禁用点击，UI 路由和 TSF 也拒绝旧候选提交。UI 将 Action 和 Viewport 发送给当前快照的来源连接；`candidates` 是完整结果，`visible_ids` 是当前页。Named Pipe 的 revision 在每个 TSF 实例内单调递增。UI 为接受的快照分配跨连接递增的显示 revision，使不同实例重复的来源 revision 不会让旧界面操作作用于新实例。

每份 Snapshot 的初始 viewport 使用 `navigation_id=0`。TSF 给导航分配递增的 `navigation_id`，viewport 回传最后应用的编号。TSF 暂存导航之后的按键，直到同一 revision 和 navigation_id 的报告到达；旧编号报告不能恢复旧页缓存。即使导航被页边界夹住，UI 也必须报告其编号。等待超过 500 ms 时，下一次键回调将结束组合并保留原始预编辑及暂存的输入文本。

导航枚举的 JSON 形状是 `{"move":{"delta":1}}` 或 `{"page":{"delta":1}}`；SettingsOpen 只触发设置窗口显示。

### hello — TSF -> UI

```json
{
  "channel": "hello",
  "payload": {
    "protocol_version": 5,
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
      "protocol_version": 5,
      "revision": 3,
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
      "protocol_version": 5,
      "revision": 4,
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
      "protocol_version": 5,
      "revision": 4,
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
      "revision": 3,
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
      "revision": 3,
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
      "revision": 3,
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
      "type": "cancel",
      "revision": 3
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
      "revision": 3,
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

这一层使用 Tauri 的 `invoke(command, arguments)` 和命名事件。下面是应用命令的参数/返回值或事件 payload；Tauri 负责自己的传输封装。候选快照、导航、操作和 viewport 使用 UI 分配的显示 revision；Rust 校验当前显示快照后，转发到来源 TSF 时映射回 Named Pipe revision，并使用上面的 kind/channel 包装。以下示例将来源 revision=3 映射为显示 revision=103。

### settings_get_state — WebView invoke -> Rust

参数为空，成功返回完整 `SettingsState`。Octagram 模型在 `octagram_models` 中单独列出；`enabled` 至多有一个为 true。

```json
{
  "profile_id": "pinyin",
  "learning_enabled": true,
  "max_correction_edits": 1,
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
  "user_entries": []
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
    "profile_id": "pinyin",
    "dictionary_ids": [],
    "learning_enabled": true,
    "max_correction_edits": 1,
    "log_level": "warn",
    "octagram_model_id": "import-1"
  }
}
```

成功返回：

```json
{
  "engine_build": "0.1.0",
  "config_generation": 8,
  "dictionary_size": 123,
  "session_count": 0
}
```

### candidate_action — WebView invoke -> Rust

参数：

```json
{
  "action": {
    "type": "select",
    "revision": 103,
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
    "revision": 103,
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
  "protocol_version": 5,
  "revision": 103,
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
  "revision": 103,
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
