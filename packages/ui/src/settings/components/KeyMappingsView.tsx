import type { CandidateNav, KeyMapping } from "../../types";
import * as keys from "../../keyCodes";

type MappingKey = KeyMapping["key"];

const virtualKeyNames: Record<number, string> = {
  [keys.VK_BACK]: "Backspace",
  [keys.VK_TAB]: "Tab",
  [keys.VK_RETURN]: "Enter",
  [keys.VK_SHIFT]: "Shift",
  [keys.VK_CONTROL]: "Ctrl",
  [keys.VK_MENU]: "Alt",
  [keys.VK_CAPITAL]: "Caps Lock",
  [keys.VK_ESCAPE]: "Esc",
  [keys.VK_SPACE]: "Space",
  [keys.VK_PRIOR]: "Page Up",
  [keys.VK_NEXT]: "Page Down",
  [keys.VK_END]: "End",
  [keys.VK_HOME]: "Home",
  [keys.VK_LEFT]: "←",
  [keys.VK_UP]: "↑",
  [keys.VK_RIGHT]: "→",
  [keys.VK_DOWN]: "↓",
  [keys.VK_SNAPSHOT]: "Print Screen",
  [keys.VK_INSERT]: "Insert",
  [keys.VK_DELETE]: "Delete",
  [keys.VK_LWIN]: "Win",
  [keys.VK_RWIN]: "Win",
  [keys.VK_LSHIFT]: "左 Shift",
  [keys.VK_RSHIFT]: "右 Shift",
  [keys.VK_LCONTROL]: "左 Ctrl",
  [keys.VK_RCONTROL]: "右 Ctrl",
  [keys.VK_LMENU]: "左 Alt",
  [keys.VK_RMENU]: "右 Alt",
  [keys.VK_OEM_1]: ";",
  [keys.VK_OEM_PLUS]: "=",
  [keys.VK_OEM_COMMA]: ",",
  [keys.VK_OEM_MINUS]: "-",
  [keys.VK_OEM_PERIOD]: ".",
  [keys.VK_OEM_2]: "/",
  [keys.VK_OEM_3]: "`",
  [keys.VK_OEM_4]: "[",
  [keys.VK_OEM_5]: "\\",
  [keys.VK_OEM_6]: "]",
  [keys.VK_OEM_7]: "'",
};

function keyName(key: MappingKey): string {
  const virtualKey = key.virtual_key;
  if (virtualKey >= keys.VK_A && virtualKey <= keys.VK_Z) return String.fromCharCode(virtualKey);
  if (virtualKey >= keys.VK_0 && virtualKey <= keys.VK_9) return String.fromCharCode(virtualKey);
  if (virtualKey >= keys.VK_F1 && virtualKey <= keys.VK_F24) return `F${virtualKey - keys.VK_F1 + 1}`;
  return virtualKeyNames[virtualKey] ?? `VK ${virtualKey.toString(16).toUpperCase().padStart(2, "0")}`;
}

function modifierNames(key: MappingKey): string[] {
  const modifiers = key.modifiers;
  return [
    (modifiers & keys.KEY_MODIFIERS.CONTROL) !== 0 ? "Ctrl" : "",
    (modifiers & keys.KEY_MODIFIERS.ALT) !== 0 ? "Alt" : "",
    (modifiers & keys.KEY_MODIFIERS.SHIFT) !== 0 ? "Shift" : "",
    (modifiers & keys.KEY_MODIFIERS.SUPER) !== 0 ? "Win" : "",
  ].filter(Boolean);
}

function keyConditions(key: MappingKey): string[] {
  const conditions: string[] = [];
  if (key.input_mode === "chinese") conditions.push("中文模式");
  else if (key.input_mode === "english") conditions.push("英文模式");
  else conditions.push("不限模式");

  if (key.when_composing === true) conditions.push("预编辑中");
  else if (key.when_composing === false) conditions.push("空闲时");
  else conditions.push("不限预编辑状态");

  if (key.scan_code != null) {
    conditions.push(`扫描码 ${key.scan_code.toString(16).toUpperCase().padStart(2, "0")}`);
  }
  if (key.extended != null) conditions.push(key.extended ? "扩展键" : "普通键");
  if (key.unicode != null) conditions.push(`字符 ${key.unicode}`);
  return conditions;
}

function navigationDescription(nav: CandidateNav): string {
  const delta = "move" in nav ? nav.move.delta : nav.page.delta;
  const direction = delta < 0 ? "上" : "下";
  return "page" in nav ? `翻${direction}一页` : `选择${direction}一个候选`;
}

function outputDescription(output: KeyMapping["output"]): { title: string; value?: string } {
  switch (output.type) {
    case "insert_code": return { title: "输入编码", value: output.text };
    case "commit_text": return { title: "提交文本", value: output.text };
    case "commit_text_after_composition": return { title: "结束组字并输入", value: output.text };
    case "enter_extension_or_commit_text": return { title: "进入扩展模式或结束组字并输入", value: output.text };
    case "alternate_text_after_composition": {
      const first = output.first;
      const second = output.second;
      return { title: "交替输入", value: `${first} → ${second}` };
    }
    case "move_cursor": {
      const delta = output.delta;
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
  }
}

export function KeyMappingsView({ mappings }: { mappings: KeyMapping[] }) {
  return (
    <div className="key-mappings-view">
      <div className="key-mappings-summary">
        {`共 ${mappings.length} 项映射`}
      </div>
      {mappings.length === 0 ? (
        <div className="key-mappings-empty">当前没有按键映射</div>
      ) : (
        <div className="key-mapping-list" role="list" aria-label="按键映射配置">
          {mappings.map((mapping, index) => {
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
      )}
    </div>
  );
}
