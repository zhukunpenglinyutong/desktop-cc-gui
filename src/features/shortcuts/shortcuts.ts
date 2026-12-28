/**
 * 快捷键字符串协议层（自旧版 desktop-cc-gui 移植，去掉原生菜单桥接）。
 *
 * 字符串格式统一小写 `cmd+ctrl+alt+shift+key`：
 * - cmd/meta、ctrl/control、alt/option 同义；
 * - mac 精确比对四个修饰键；非 mac 把 cmd 映射到 ctrlKey，
 *   双写 cmd+ctrl 表示需同时按 Meta+Ctrl；
 * - shift 对 "+"/"_" 等 shifted 字符宽容（OPTIONAL_SHIFT_ALIASES）。
 */

export type ShortcutDefinition = {
  key: string;
  meta: boolean;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
};

const KEY_LABELS: Record<string, string> = {
  " ": "Space",
  space: "Space",
  escape: "Esc",
  enter: "↵",
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
};

const SHIFTED_KEY_ALIASES: Record<string, string> = {
  "~": "`",
  "!": "1",
  "@": "2",
  "#": "3",
  $: "4",
  "%": "5",
  "^": "6",
  "&": "7",
  "*": "8",
  "(": "9",
  ")": "0",
  _: "-",
  "+": "=",
  "{": "[",
  "}": "]",
  "|": "\\",
  ":": ";",
  '"': "'",
  "<": ",",
  ">": ".",
  "?": "/",
};

const OPTIONAL_SHIFT_ALIASES: Record<string, true> = { "+": true, _: true };

const TEXT_KEY_LABELS: Record<string, string> = {
  " ": "Space",
  space: "Space",
  escape: "Esc",
  esc: "Esc",
  enter: "Enter",
  return: "Enter",
  tab: "Tab",
  backspace: "Backspace",
  delete: "Delete",
  arrowup: "Up",
  arrowdown: "Down",
  arrowleft: "Left",
  arrowright: "Right",
};

const MODIFIER_KEYS: Record<string, true> = { shift: true, control: true, alt: true, meta: true };
const KEY_ALIASES: Record<string, string> = {
  down: "arrowdown",
  esc: "escape",
  left: "arrowleft",
  return: "enter",
  right: "arrowright",
  up: "arrowup",
};

function formatShortcutKeyLabel(
  key: string,
  labels: Record<string, string>,
): string {
  return (
    labels[key] ??
    (key.length === 1 || /^f\d{1,2}$/.test(key) ? key.toUpperCase() : key)
  );
}

export function normalizeShortcutKey(key: string): string | null {
  const normalized = key.toLowerCase();
  if (MODIFIER_KEYS[normalized]) {
    return null;
  }
  const shiftedAlias = SHIFTED_KEY_ALIASES[normalized];
  if (shiftedAlias) {
    return shiftedAlias;
  }
  if (normalized === " ") {
    return "space";
  }
  return KEY_ALIASES[normalized] ?? normalized;
}

function matchesShiftModifier(
  event: KeyboardEvent,
  parsed: ShortcutDefinition,
): boolean {
  if (parsed.shift === event.shiftKey) {
    return true;
  }
  return (
    !parsed.shift && event.shiftKey && OPTIONAL_SHIFT_ALIASES[event.key]
  );
}

export function parseShortcut(
  value: string | null | undefined,
): ShortcutDefinition | null {
  if (!value) {
    return null;
  }
  const parts = value
    .split("+")
    .map((part) => part.trim().toLowerCase())
    .filter(Boolean);
  if (parts.length === 0) {
    return null;
  }
  const key = normalizeShortcutKey(parts[parts.length - 1] ?? "");
  if (!key || MODIFIER_KEYS[key]) {
    return null;
  }
  return {
    key,
    meta: parts.includes("cmd") || parts.includes("meta"),
    ctrl: parts.includes("ctrl") || parts.includes("control"),
    alt: parts.includes("alt") || parts.includes("option"),
    shift: parts.includes("shift"),
  };
}

export function formatShortcutForPlatform(
  value: string | null | undefined,
  isMac: boolean = isMacPlatform(),
): string {
  if (!value) return "Not set";
  return splitShortcutForPlatform(value, isMac)?.join(isMac ? "" : "+") ?? value;
}

export function splitShortcutForPlatform(
  value: string | null | undefined,
  isMac: boolean = isMacPlatform(),
): string[] | null {
  const parsed = parseShortcut(value);
  if (!parsed) return null;

  const keys: string[] = [];
  if (isMac) {
    if (parsed.meta) keys.push("⌘");
    if (parsed.ctrl) keys.push("⌃");
  } else {
    if (parsed.meta && parsed.ctrl) keys.push("Meta");
    if (parsed.meta || parsed.ctrl) keys.push("Ctrl");
  }
  if (parsed.alt) keys.push(isMac ? "⌥" : "Alt");
  if (parsed.shift) keys.push(isMac ? "⇧" : "Shift");
  keys.push(formatShortcutKeyLabel(parsed.key, isMac ? KEY_LABELS : TEXT_KEY_LABELS));
  return keys;
}

/**
 * 录制用：把 keydown 事件转成快捷键字符串。要求主修饰键（cmd/ctrl/alt），
 * 唯一例外是 shift+tab（允许录入）。无法构成快捷键时返回 null。
 */
export function buildShortcutValue(event: KeyboardEvent): string | null {
  const key = normalizeShortcutKey(event.key);
  if (!key) {
    return null;
  }
  const hasPrimaryModifier = event.metaKey || event.ctrlKey || event.altKey;
  const allowShiftOnly = event.shiftKey && key === "tab";
  if (!hasPrimaryModifier && !allowShiftOnly) {
    return null;
  }
  const modifiers = [];
  if (event.metaKey) {
    modifiers.push("cmd");
  }
  if (event.ctrlKey) {
    modifiers.push("ctrl");
  }
  if (event.altKey) {
    modifiers.push("alt");
  }
  if (event.shiftKey) {
    modifiers.push("shift");
  }
  return [...modifiers, key].join("+");
}

export function matchesShortcutForPlatform(
  event: KeyboardEvent,
  value: string | null | undefined,
  isMac: boolean = isMacPlatform(),
): boolean {
  const parsed = parseShortcut(value);
  return !!parsed && normalizeShortcutKey(event.key) === parsed.key && matchesModifiers(event, parsed, isMac);
}

export function matchesModifiers(event: KeyboardEvent, parsed: ShortcutDefinition, isMac: boolean): boolean {
  if (isMac) {
    return (
      parsed.meta === event.metaKey &&
      parsed.ctrl === event.ctrlKey &&
      parsed.alt === event.altKey &&
      matchesShiftModifier(event, parsed)
    );
  }
  const wantsPrimary = parsed.meta || parsed.ctrl;
  const wantsMeta = parsed.meta && parsed.ctrl;
  return (
    wantsPrimary === event.ctrlKey &&
    wantsMeta === event.metaKey &&
    parsed.alt === event.altKey &&
    matchesShiftModifier(event, parsed)
  );
}

export function isEditableShortcutTarget(
  target: EventTarget | Element | null | undefined,
): boolean {
  if (typeof HTMLElement === "undefined" || !(target instanceof HTMLElement)) {
    return false;
  }
  if (target.isContentEditable) {
    return true;
  }
  return Boolean(
    target.closest(
      'input, textarea, select, [contenteditable=""], [contenteditable="true"], [role="textbox"]',
    ),
  );
}

export function isMacPlatform(): boolean {
  if (typeof navigator === "undefined") {
    return false;
  }
  return /Mac|iPhone|iPad|iPod/.test(navigator.platform);
}

export function getDefaultInterruptShortcut(): string {
  return isMacPlatform() ? "ctrl+c" : "ctrl+shift+c";
}
