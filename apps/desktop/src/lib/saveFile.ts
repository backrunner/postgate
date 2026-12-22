import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";

/**
 * Ask the user where to save `data` and write it there. The webview ignores
 * `<a download>` clicks, so files have to go through the native dialog.
 * Resolves to false when the dialog is cancelled; rejects when writing fails.
 */
export async function saveFile(
  defaultPath: string,
  data: Uint8Array | string,
): Promise<boolean> {
  const path = await save({ defaultPath });
  if (!path) return false;
  const bytes = typeof data === "string" ? new TextEncoder().encode(data) : data;
  await invoke("save_file", { path, contents: Array.from(bytes) });
  return true;
}
