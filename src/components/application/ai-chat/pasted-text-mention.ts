const LONG_PASTE_LENGTH = 4000;
const PENDING_PATH = /^\/\.ccgui-paste-pending\/\d+(?:-\d+){3}$/;
const PENDING_MENTION = /@"\/\.ccgui-paste-pending\/\d+(?:-\d+){3}"/;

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
