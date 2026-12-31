import { invokeSettings } from "./ipc";

// Valid typed calls compile cleanly.
async function verifyValidCommands() {
  const state = await invokeSettings("settings_get_state", undefined);
  if (state) {
    const _dictCount: number = state.dictionaries.length;
    void _dictCount;
  }

  const updated = await invokeSettings("settings_update", {
    change: { type: "engine", learning_enabled: false },
  });
  // `settings_update` omits resource lists unless rebuilt or octagram-changed; optional property access is required.
  if (updated) {
    // @ts-expect-error dictionaries is optional on SettingsUpdate
    const _mustCheckOptional: number = updated.dictionaries.length;
    void _mustCheckOptional;
  }

  const page = await invokeSettings("settings_user_data", {
    request: {
      op: "list_entries",
      layer: "frequency",
      offset: 0,
      page_size: 8,
      sort: "frequency",
      search: "",
    },
  });
  void page;
}

// Negative type assertions catch command/arg drift at compile time.
async function verifyInvalidCommands() {
  // @ts-expect-error unknown command name must fail
  await invokeSettings("settings_nonexistent", undefined);

  // @ts-expect-error missing required `change` payload
  await invokeSettings("settings_update", {});

  // @ts-expect-error invalid SettingsChange discriminant
  await invokeSettings("settings_update", { change: { type: "invalid_change" } });

  // @ts-expect-error wrong type for page_size
  await invokeSettings("settings_user_data", { request: { op: "list_entries", layer: "frequency", offset: 0, page_size: "8", sort: "frequency", search: "" } });

  // @ts-expect-error unknown sort discriminant
  await invokeSettings("settings_user_data", { request: { op: "list_entries", layer: "frequency", offset: 0, page_size: 8, sort: "by_weight", search: "" } });

  // @ts-expect-error missing required `search`
  await invokeSettings("settings_user_data", { request: { op: "list_entries", layer: "frequency", offset: 0, page_size: 8, sort: "frequency" } });
}

void verifyValidCommands;
void verifyInvalidCommands;
