import type { PastedTextAttachments } from "@/lib/ipc";
import { readStoredJson, writeStored } from "@/lib/storage";

const LONG_PASTE_LENGTH = 4000;
const PENDING_PATH = /^\/\.ccgui-paste-pending\/\d+(?:-\d+){3}$/;
const PENDING_MENTION = /@"\/\.ccgui-paste-pending\/\d+(?:-\d+){3}"/;

// A filename alone cannot distinguish an attachment from a project file.
// Keep a bounded list of exact native identities across recovery eviction.
// Only generated paths may be persisted, never the clipboard or prompt.
const ISSUED_KEY = "ccgui-next.issuedPastedTexts";
const ISSUED_LIMIT = 512;
const GENERATED_PATH = /\/pasted-texts\/paste-[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}\.txt"?$/i;
const issued = new Set(readStoredJson(ISSUED_KEY, (value) => {
  if (!Array.isArray(value)) return null;
  return value.slice(-ISSUED_LIMIT).filter((item): item is string =>
    typeof item === "string" && GENERATED_PATH.test(item) && canonicalMention(item) === item);
}) ?? []);

function canonicalMention(mention: string): string | null {
  const match = /^@(?:"([^"\r\n]+)"|([^\s"]+))$/.exec(mention);
  return match ? pastedTextMention(match[1] ?? match[2]) : null;
}

export function registerIssuedPastedTextMention(mention: string): void {
  const canonical = canonicalMention(mention);
  if (!canonical || issued.has(canonical)) return;
  issued.add(canonical);
  if (issued.size > ISSUED_LIMIT) issued.delete(issued.values().next().value!);
  if (GENERATED_PATH.test(canonical)) {
    writeStored(ISSUED_KEY, JSON.stringify([...issued].filter(path => GENERATED_PATH.test(path))));
  }
}

export function isIssuedPastedTextMention(mention: string): boolean {
  const canonical = canonicalMention(mention);
  return canonical !== null && issued.has(canonical);
}

type Paste = PastedTextAttachments[string];
interface Padding { left: boolean; right: boolean }

// Keep the history span immutable. Track surviving separators on each local copy,
// so a space typed after recalling a trimmed prompt belongs to the user.
const padding = new WeakMap<Paste, Padding>();

export function createPastedText(mention: string, original: string, generated: Padding): Paste {
  const inserted = (generated.left ? " " : "") + mention + (generated.right ? " " : "");
  const paste = { inserted, original };
  padding.set(paste, generated);
  return paste;
}

export function pastePadding(mention: string, paste: Paste): Padding {
  // Existing queue snapshots may only have the two wire fields.
  return padding.get(paste) ?? {
    left: paste.inserted.startsWith(" " + mention),
    right: paste.inserted.endsWith(mention + " "),
  };
}

// Neither the retry clone nor IPC carries the WeakMap. Encode only the
// separators still owned by this chip before crossing either boundary.
export function pasteForSend(mention: string, paste: Paste): Paste {
  const generated = padding.get(paste);
  return generated ? createPastedText(mention, paste.original, generated) : paste;
}

export function pasteForText(text: string, mention: string, paste: Paste, clone = false): Paste {
  const at = text.indexOf(mention);
  const previous = pastePadding(mention, paste);
  const left = previous.left && at > 0 && text[at - 1] === " ";
  const right = previous.right && at >= 0 && text[at + mention.length] === " ";
  if (!clone && previous.left === left && previous.right === right) return paste;
  const copy = { inserted: paste.inserted, original: paste.original };
  padding.set(copy, { left, right });
  return copy;
}

export function isLongTextPaste(text: string): boolean {
  // Count user-visible line breaks once, but measure and persist the exact clipboard bytes.
  if (text.length <= LONG_PASTE_LENGTH || !text.trim() || text.length > 2 * 1024 * 1024) return false;
  if (new TextEncoder().encode(text).length > 2 * 1024 * 1024) return false;
  let characters = 0;
  for (const _ of plainPastedText(text)) {
    if (++characters > LONG_PASTE_LENGTH) return true;
  }
  return false;
}

export function pendingPastedTextMention(): string {
  const id = crypto.getRandomValues(new Uint32Array(4)).join("-");
  // Quoting gives the temporary chip an exact boundary, even mid-word.
  return '@"/.ccgui-paste-pending/' + id + '"';
}

export function isPendingPastedTextPath(path: string): boolean {
  return PENDING_PATH.test(path);
}

export function hasPendingPastedText(draft: string): boolean {
  return PENDING_MENTION.test(draft);
}

export function pastedTextMention(rawPath: string): string | null {
  const windowsPath = /^(?:\\|\/+[a-z]:[\\/]|[a-z]:[\\/]|\/\/\?\/)/i.test(rawPath);
  const path = (windowsPath ? rawPath.replace(/\\/g, "/") : rawPath)
    .replace(/^\/\/\?\/UNC\//i, "//")
    .replace(/^\/\/\?\//, "")
    .replace(/^\/+(?=[a-z]:\/)/i, "");
  if (!/^(?:\/|[a-z]:\/)/i.test(path) || /["\r\n]/.test(path)) return null;
  return /[\s@]/.test(path) ? '@"' + path + '"' : "@" + path;
}

export function plainPastedText(text: string): string {
  return text.replace(/\r\n?/g, "\n");
}
