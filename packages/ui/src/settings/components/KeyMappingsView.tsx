type JsonObject = Record<string, unknown>;

type KeyMapping = {
  key: JsonObject;
  output: JsonObject;
};

const virtualKeyNames: Record<number, string> = {
  8: "Backspace",
  9: "Tab",
  13: "Enter",
  16: "Shift",
  17: "Ctrl",
  18: "Alt",
  20: "Caps Lock",
  27: "Esc",
  32: "Space",
  33: "Page Up",
  34: "Page Down",
  35: "End",
  36: "Home",
  37: "←",
  38: "↑",
  39: "→",
  40: "↓",
  44: "Print Screen",
  45: "Insert",
  46: "Delete",
  91: "Win",
  92: "Win",
  186: ";",
  187: "=",
  188: ",",
  189: "-",
  190: ".",
  191: "/",
  192: "`",
  219: "[",
  220: "\\",
  221: "]",
  222: "'",
};

function isJsonObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseMappings(serializedMappings: string): { mappings: (KeyMapping | null)[]; malformed: boolean } {
  try {
    const parsed: unknown = JSON.parse(serializedMappings);
    if (!Array.isArray(parsed)) return { mappings: [], malformed: true };
    return {
      mappings: parsed.map((item) =>
        isJsonObject(item) && isJsonObject(item.key) && isJsonObject(item.output)
          ? { key: item.key, output: item.output }
          : null,
      ),
      malformed: false,
    };
  } catch {
    return { mappings: [], malformed: true };
  }
}

function keyName(key: JsonObject): string {
  const virtualKey = key.virtual_key;
  const unicode = key.unicode;
  if (typeof virtualKey !== "number" || !Number.isInteger(virtualKey)) {
    return typeof unicode === "string" ? unicode : "未指定按键";
  }
  if (virtualKey === 0) return typeof unicode === "string" ? unicode : "未指定按键";
  if (virtualKey >= 0x41 && virtualKey <= 0x5a) return String.fromCharCode(virtualKey);
  if (virtualKey >= 0x30 && virtualKey <= 0x39) return String.fromCharCode(virtualKey);
  if (virtualKey >= 0x70 && virtualKey <= 0x87) return `F${virtualKey - 0x6f}`;
  return virtualKeyNames[virtualKey] ?? `VK ${virtualKey.toString(16).toUpperCase().padStart(2, "0")}`;
}

function modifierNames(key: JsonObject): string[] {
  const modifiers = typeof key.modifiers === "number" && Number.isInteger(key.modifiers) ? key.modifiers : 0;
  return [
    (modifiers & 2) !== 0 ? "Ctrl" : "",
    (modifiers & 4) !== 0 ? "Alt" : "",
    (modifiers & 1) !== 0 ? "Shift" : "",
    (modifiers & 8) !== 0 ? "Win" : "",
  ].filter(Boolean);
}

function keyConditions(key: JsonObject): string[] {
  const conditions: string[] = [];
  if (key.input_mode === "chinese") conditions.push("中文模式");
  else if (key.input_mode === "english") conditions.push("英文模式");
  else conditions.push("不限模式");

  if (key.when_composing === true) conditions.push("预编辑中");
  else if (key.when_composing === false) conditions.push("空闲时");
  else conditions.push("不限预编辑状态");

  if (typeof key.scan_code === "number" && Number.isInteger(key.scan_code)) {
    conditions.push(`扫描码 ${key.scan_code.toString(16).toUpperCase().padStart(2, "0")}`);
  }
  if (typeof key.extended === "boolean") conditions.push(key.extended ? "扩展键" : "普通键");
  if (typeof key.unicode === "string" && key.virtual_key !== 0) conditions.push(`字符 ${key.unicode}`);
  return conditions;
}

function textValue(output: JsonObject, property: string): string | undefined {
  const value = output[property];
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

function navigationDescription(nav: unknown): string {
  if (!isJsonObject(nav)) return "候选导航";
  for (const kind of ["move", "page"] as const) {
    const movement = nav[kind];
    if (!isJsonObject(movement) || typeof movement.delta !== "number") continue;
    const direction = movement.delta < 0 ? "上" : movement.delta > 0 ? "下" : "当前";
    return kind === "page" ? `翻${direction}一页` : `选择${direction}一个候选`;
  }
  return "候选导航";
}

function outputDescription(output: JsonObject): { title: string; value?: string } {
  switch (output.type) {
    case "insert_code": return { title: "输入编码", value: textValue(output, "text") };
    case "commit_text": return { title: "提交文本", value: textValue(output, "text") };
    case "commit_text_after_composition": return { title: "结束组字并输入", value: textValue(output, "text") };
    case "alternate_text_after_composition": {
      const first = textValue(output, "first");
      const second = textValue(output, "second");
      return { title: "交替输入", value: first && second ? `${first} → ${second}` : first ?? second };
    }
    case "move_cursor": {
      const delta = typeof output.delta === "number" ? output.delta : 0;
      const direction = delta < 0 ? "左" : delta > 0 ? "右" : "停留";
      return { title: `光标向${direction}移动`, value: delta === 0 ? undefined : `${Math.abs(delta)} 位` };
    }
    case "backspace": return { title: "删除光标前的字符" };
    case "delete": return { title: "删除光标后的字符" };
    case "cancel": return { title: "取消当前输入" };
    case "commit": return { title: "提交当前输入" };
    case "select_candidate": return { title: "选中当前候选" };
    case "select_candidate_at": return { title: `选择第 ${output.ordinal} 个候选` };
    case "navigate": return { title: navigationDescription(output.nav) };
    case "toggle_input_mode": return { title: "切换中英文模式" };
    case "consume": return { title: "忽略按键" };
    case "pass_through": return { title: "交由当前应用处理" };
    default: return { title: "映射动作无法识别" };
  }
}

export function KeyMappingsView({ serializedMappings }: { serializedMappings: string }) {
  const { mappings, malformed } = parseMappings(serializedMappings);

  return (
    <div className="key-mappings-view">
      <div className="key-mappings-summary">
        {malformed ? "映射配置暂时无法读取" : `共 ${mappings.length} 项映射`}
      </div>
      {!malformed && mappings.length === 0 ? (
        <div className="key-mappings-empty">当前没有按键映射</div>
      ) : null}
      {!malformed && mappings.length > 0 ? (
        <div className="key-mapping-list" role="list" aria-label="按键映射配置">
          {mappings.map((mapping, index) => {
            if (!mapping) {
              return <div className="key-mapping-row key-mapping-unavailable" role="listitem" key={index}>第 {index + 1} 项映射格式无法识别</div>;
            }
            const modifiers = modifierNames(mapping.key);
            const keyLabel = keyName(mapping.key);
            const chord = [...modifiers, keyLabel].join(" + ");
            const output = outputDescription(mapping.output);
            return (
              <div className="key-mapping-row" role="listitem" key={index}>
                <div className="key-mapping-trigger">
                  <span className="key-mapping-label">按下</span>
                  <div className="key-mapping-keys" aria-label={chord}>
                    {modifiers.map((modifier) => <kbd key={modifier}>{modifier}</kbd>)}
                    {modifiers.length > 0 ? <span aria-hidden="true">+</span> : null}
                    <kbd>{keyLabel}</kbd>
                  </div>
                </div>
                <span className="key-mapping-arrow" aria-hidden="true">→</span>
                <div className="key-mapping-result">
                  <strong>{output.title}</strong>
                  {output.value ? <code>{output.value}</code> : null}
                </div>
                <div className="key-mapping-conditions">
                  {keyConditions(mapping.key).map((condition) => <span key={condition}>{condition}</span>)}
                </div>
              </div>
            );
          })}
        </div>
      ) : null}
    </div>
  );
}
