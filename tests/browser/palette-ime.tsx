import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { SettingsShell } from "../../src/components/application/settings/settings-shell";
import { CommandPalette } from "../../src/features/commands/CommandPalette";
import { startShortcutRuntime } from "../../src/features/shortcuts/runtime";
import { isMacPlatform } from "../../src/features/shortcuts/shortcuts";

const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
let settingsClosed = false;
const stop = startShortcutRuntime();
const root = createRoot(document.getElementById("fixture")!);
root.render(
  <>
    <SettingsShell
      ariaLabel="Settings"
      groups={[]}
      titles={{ general: "Settings" }}
      renderPage={() => null}
      onClose={() => { settingsClosed = true; }}
    />
    <CommandPalette />
  </>,
);

async function checkEscape() {
  await frame();
  await frame();
  window.dispatchEvent(new KeyboardEvent("keydown", {
    key: "k", metaKey: isMacPlatform(), ctrlKey: !isMacPlatform(),
  }));
  await frame();
  const input = document.querySelector<HTMLInputElement>(".palette-search-field")!;
  const dialog = input.closest("dialog")!;
  if (!dialog.open || document.activeElement !== input) throw new Error("Palette did not open");

  // WebKit queues a real cancel even on synthetic Escape. Other engines can
  // exercise the same path through requestClose while the key is still down.
  let cancelled = false;
  dialog.addEventListener("cancel", () => { cancelled = true; }, { once: true });
  const escape = { key: "Escape", bubbles: true, cancelable: true };
  input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  const key = new KeyboardEvent("keydown", { ...escape, isComposing: true });
  input.dispatchEvent(key);
  input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
  await frame();
  await frame();
  if (!cancelled) dialog.requestClose();
  input.dispatchEvent(new KeyboardEvent("keyup", escape));
  await frame();
  if (!cancelled || key.defaultPrevented || !dialog.open || settingsClosed) {
    throw new Error("IME Escape was consumed or dismissed a dialog");
  }
  // A fast key release can precede WebKit's queued cancel.
  input.dispatchEvent(new KeyboardEvent("keydown", { ...escape, keyCode: 229 }));
  input.dispatchEvent(new KeyboardEvent("keyup", escape));
  await frame();
  await frame();
  if (!dialog.open || settingsClosed) throw new Error("Late IME cancel dismissed a dialog");
  input.dispatchEvent(new KeyboardEvent("keydown", escape));
  await frame();
  if (dialog.open || settingsClosed) throw new Error("Escape should close only the palette");
}

checkEscape()
  .then(() => { document.title = "PASS"; })
  .catch((error) => { document.title = `FAIL: ${error.message}`; })
  .finally(() => { stop(); root.unmount(); });
