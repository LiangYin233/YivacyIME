import { invokeSettings } from "./ipc";
import type { EngineRuntimeStatus } from "./types";

/** Checked by tsc; this module is not imported by either application entry. */
export async function checkCommandTypes() {
  const status: EngineRuntimeStatus | null | undefined = await invokeSettings("settings_get_engine_status", undefined);
  await invokeSettings("settings_set_learning", { enabled: true });
  // @ts-expect-error The command name must exist.
  await invokeSettings("settings_get_engine_stats", undefined);
  // @ts-expect-error Backend argument names are part of the command contract.
  await invokeSettings("settings_set_max_correction_edits", { max_correction_edits: 1 });
  // @ts-expect-error Import commands require their path.
  await invokeSettings("settings_import_dictionary", {});
  // @ts-expect-error The result type follows the selected command.
  const path: string | undefined = await invokeSettings("settings_get_engine_status", undefined);
  return { status, path };
}
