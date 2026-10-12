# 通信 JSON 示例

以下 Named Pipe 示例由当前 `yivacy-ipc` Rust 编码器生成，并通过对应解码器往返验证。候选、词库、时间戳和配置代数是示意数据；各块展示消息形状，不是需要依次执行的完整会话。

机器可读集合见 [communication-json.json](communication-json.json)，其中 `pipe_examples[].message` 是实际帧的 JSON 载荷。外层示例标签和方向用于说明。

## 帧格式

每个 Named Pipe 帧是 **4 字节大端长度 + UTF-8 JSON**。长度计算 JSON 的 UTF-8 字节数，载荷最大 65,536 字节。下方代码块省略二进制长度头；空白排版可以不同。

## 引擎通道

`\\.\pipe\YivacyIme.Engine.v2` 由 server 监听。TSF 使用长连接，设置 UI 和工具也可直接连接；每条连接先发送 Hello 并等待 Hello 响应，再按一请求、一响应的顺序通信。

Attach 创建 document session，并返回 revision=0 的 Update。Input 的 revision 必须对应上一份 Update；编辑或提交成功后收到新的 Update。UTF-16 数组 `[115,104,117]` 表示 `shu`，`[20070]` 表示 `书`。

Apply 的 generation 由 server 分配；成功后现有连接需要重新 Hello 并 Attach。Status 也用于存活探测。Detach 返回 Ack，Shutdown 的确认在进程退出前发送。

### hello — TSF/tool -> server

```json
{
  "kind": "hello",
  "payload": {
    "protocol_version": 2,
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
    "protocol_version": 2,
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
    "protocol_version": 2,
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
    "context_id": "ctx-1",
    "profile_id": "pinyin"
  }
}
```

### attach-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "context_id": "ctx-1",
    "view": {
      "revision": 0,
      "composing": false,
      "preedit_utf16": [],
      "cursor_utf16": 0,
      "commit_utf16": null,
      "end_composition": false,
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
    "context_id": "ctx-1",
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

### input-update — server -> client

```json
{
  "kind": "update",
  "payload": {
    "context_id": "ctx-1",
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
    "context_id": "ctx-1",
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
    "context_id": "ctx-1",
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
    "context_id": "ctx-1",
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
    "context_id": "ctx-1",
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
    "context_id": "ctx-1",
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
    "context_id": "ctx-1",
    "view": {
      "revision": 4,
      "composing": false,
      "preedit_utf16": [],
      "cursor_utf16": 0,
      "commit_utf16": [
        20070
      ],
      "end_composition": true,
      "candidates": []
    }
  }
}
```

### detach — TSF -> server

```json
{
  "kind": "detach",
  "payload": {
    "context_id": "ctx-1"
  }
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
      "protocol_version": 2,
      "config_generation": 7,
      "profile_id": "pinyin",
      "pack_id": "example",
      "dictionary_size": 2,
      "session_count": 1,
      "clients": [
        {
          "client_id": "tsf-2a-1",
          "client_build": "0.1.0",
          "contexts": 1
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
    "context_id": "ctx-1",
    "code": 2001
  }
}
```

### error-hello-required — server -> client

```json
{
  "kind": "error",
  "payload": {
    "context_id": null,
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

`\\.\pipe\YivacyIme.Ui.v2` 由单实例 UI 监听，每个 TSF text service 主动连接。UI Hello 没有单独回复，随后直接交换 Candidate 消息。

Snapshot 的 visible 控制显示和隐藏。UI 将 Action 和 Viewport 发送给当前快照的来源连接，并校验 context_id/revision；`candidates` 是完整结果，`visible_ids` 是当前页。

导航枚举的 JSON 形状是 `{"move":{"delta":1}}` 或 `{"page":{"delta":1}}`；SettingsOpen 只触发设置窗口显示。

### hello — TSF -> UI

```json
{
  "channel": "hello",
  "payload": {
    "protocol_version": 2,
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
      "protocol_version": 2,
      "context_id": "ctx-1",
      "revision": 3,
      "visible": true,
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
      "protocol_version": 2,
      "context_id": "ctx-1",
      "revision": 4,
      "visible": false,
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

### intent-move — TSF -> UI

```json
{
  "channel": "candidate",
  "payload": {
    "type": "intent",
    "intent": {
      "context_id": "ctx-1",
      "revision": 3,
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
      "context_id": "ctx-1",
      "revision": 3,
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
      "context_id": "ctx-1",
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
      "context_id": "ctx-1",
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
      "context_id": "ctx-1",
      "revision": 3,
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

这一层使用 Tauri 的 `invoke(command, arguments)` 和命名事件。下面是应用命令的参数/返回值或事件 payload；Tauri 负责自己的传输封装。Rust 转发到 Named Pipe 时才使用上面的 kind/channel 包装。

### settings_apply_runtime — WebView invoke -> Rust

参数：

```json
{
  "request": {
    "profile_id": "pinyin",
    "dictionary_ids": [],
    "learning_enabled": true,
    "log_level": "warn"
  }
}
```

成功返回：

```json
{
  "accepted": true,
  "generation": 8,
  "status": "ready"
}
```

### candidate_action — WebView invoke -> Rust

参数：

```json
{
  "action": {
    "type": "select",
    "context_id": "ctx-1",
    "revision": 3,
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
    "context_id": "ctx-1",
    "revision": 3,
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
  "protocol_version": 2,
  "context_id": "ctx-1",
  "revision": 3,
  "visible": true,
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
  "context_id": "ctx-1",
  "revision": 3,
  "nav": {
    "move": {
      "delta": 1
    }
  }
}
```

## 契约与处理入口

- [引擎消息](../src/shared/ipc/src/engine.rs)与 [server host](../src/server/src/engine_host/backend.rs)。

- [UI 包装](../src/shared/ipc/src/ui.rs)、[候选消息](../src/shared/ipc/src/candidate.rs)与 [UI 路由](../src/ui/src-tauri/src/candidate_pipe.rs)。

- [公共帧收发](../src/shared/winpipe/src/lib.rs)与 [Tauri 命令](../src/ui/src-tauri/src/main.rs)。


manifest 中的 `settings: 1` 对应 `settings.rs` 保留的数据管理类型契约。当前设置页面通过 Tauri 命令调用 Rust，运行时配置应用使用上面的引擎 Apply。
