import type { Message, SessionMeta } from "@/lib/ipc";
import { isCompactCommandRow, isResumeNudgeRow } from "./internal-rows";

export type MarkdownSession = Pick<SessionMeta, "engine" | "sessionId" | "workspacePath"> &
  Partial<Pick<SessionMeta, "title" | "customTitle" | "createdAt" | "updatedAt" | "fileMtimeMs" | "remote" | "remotePath">>;

export interface MarkdownLabels {
  untitled: string;
  engine: string;
  workspace: string;
  timestamp: string;
  user: string;
  assistant: string;
  images: (count: number) => string;
}

export interface MarkdownTurn {
  role: "user" | "assistant";
  text: string;
  ts: string | null;
  imageCount: number;
}

const LEADING_CONTEXT = /^\s*(?:# AGENTS\.md instructions(?: for [^\n]*)?[ \t]*\n\s*(?=<INSTRUCTIONS>))?<(INSTRUCTIONS|environment_context|agents-instructions|user_instructions|skill|recommended_plugins|user_info|system-reminder|ide_selection|opened_file|workspace_path|image_files)>[\s\S]*?<\/\1>/;
const USER_QUERY = /^\s*<user_query>([\s\S]*)<\/user_query>\s*$/;
const INTERNAL_TAIL = /^(?:\[CCGUI internal (?:system|request)-tail\]|<!-- ccgui:(?:agy|kimi|minimax)-image-attachments -->)[ \t]*$/;

function trimBlankLines(text: string): string {
  return text.replace(/^(?:[ \t]*\n)+|(?:\n[ \t]*)+$/g, "");
}

function visibleUserText(text: string): string {
  let wrapped: RegExpExecArray | null;
  while ((wrapped = LEADING_CONTEXT.exec(text))) text = text.slice(wrapped[0].length);
  text = USER_QUERY.exec(text)?.[1] ?? text;

  if (text.includes("[CCGUI internal ") || text.includes("<!-- ccgui:")) {
    const lines = text.split("\n");
    let fence = "";
    for (const [index, line] of lines.entries()) {
      const marker = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
      if (marker) {
        if (!fence) fence = marker[1];
        else if (marker[1][0] === fence[0] && marker[1].length >= fence.length && !marker[2].trim()) fence = "";
        continue;
      }
      if (fence || (index > 0 && lines[index - 1].trim())) continue;
      if (INTERNAL_TAIL.test(line)) {
        return lines.slice(0, index).join("\n");
      }
    }
  }
  return text;
}

/** Keep only user-visible conversation content. Tool results, reasoning and
 * status rows may carry private instructions, JSON or image bytes. */
export function markdownTurn(message: Message): MarkdownTurn | null {
  if (message.role !== "user" && message.role !== "assistant") return null;
  const normalized = message.text.replace(/\r\n?/g, "\n");
  const text = trimBlankLines(message.role === "user" ? visibleUserText(normalized) : normalized);
  if (isCompactCommandRow({ role: message.role, text }) || isResumeNudgeRow({ role: message.role, text })) return null;
  const imageCount = message.images?.length ?? 0;
  return text.trim() || imageCount ? { role: message.role, text, ts: message.ts, imageCount } : null;
}

export function markdownTitle(session: MarkdownSession, fallback: string): string {
  return session.customTitle?.trim() || session.title?.trim() || fallback;
}

export function markdownFilename(title: string, fallback: string): string {
  const clean = (value: string) => value
    .replace(/[<>:"/\\|?*\u0000-\u001f\u007f]/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/\.md$/i, "")
    .replace(/^[. ]+|[. ]+$/g, "");
  const encoder = new TextEncoder();
  let name = "";
  let bytes = 0;
  // Keep the whole UTF-8 filename within common filesystem component limits.
  for (const char of clean(title) || clean(fallback) || "conversation") {
    bytes += encoder.encode(char).length;
    if (bytes > 200) break;
    name += char;
  }
  name = name.replace(/[. ]+$/g, "");
  if (/^(?:CON|PRN|AUX|NUL|COM[0-9¹²³]|LPT[0-9¹²³]|CONIN\$|CONOUT\$)(?:[ .]|$)/i.test(name)) {
    name = "_" + name;
  }
  return name + ".md";
}

function inlineText(text: string): string {
  return text.replace(/[\r\n]+/g, " ").replace(/[\\`*_{}\[\]<>#~&]/g, "\\$&");
}

function isoTimestamp(session: MarkdownSession, turns: readonly MarkdownTurn[]): string {
  for (const value of [session.createdAt, turns.find((turn) => turn.ts)?.ts, session.updatedAt, session.fileMtimeMs]) {
    if (!value) continue;
    const date = new Date(value);
    if (Number.isFinite(date.getTime())) return date.toISOString();
  }
  return "—";
}

/** Respect list and quote containers when containing an unfinished code block.
 * A list's indented closing fence must never become a top-level opener. */
function containFence(text: string): string {
  let fence = "";
  let indent = 0;
  let quote = "";
  let listIndent = 0;
  // Follow CommonMark line endings (CRLF / CR / LF): U+2028/U+2029 do not close a fence.
  for (const line of text.split(/\r\n|\r|\n/)) {
    if (fence) {
      // Fence contents are opaque. A greater-than after list indentation is
      // code text, not a newly opened blockquote container.
      let body = line;
      if (quote) {
        if (!body.startsWith(quote)) {
          if (body.trim()) fence = "";
          else continue;
        } else {
          body = body.slice(quote.length);
        }
      }
      if (!fence) {
        // Re-parse this line below as a possible new top-level fence.
      } else if (body.trim() && body.search(/\S/) < indent) {
        fence = "";
      } else {
        body = body.slice(indent);
        const close = /^ {0,3}(\x60{3,}|~{3,})[ \t]*$/.exec(body);
        if (close && close[1][0] === fence[0] && close[1].length >= fence.length) fence = "";
        continue;
      }
    }
    const quoted = /^(?: {0,3}>[ \t]?)*([\s\S]*)$/.exec(line)!;
    const quotePrefix = line.slice(0, line.length - quoted[1].length);
    const body = quoted[1];
    const list = /^( {0,3}(?:[-+*]|\d{1,9}[.)])[ \t]+)([\s\S]*)$/.exec(body);
    if (list) listIndent = list[1].length;
    else if (body.trim() && body.search(/\S/) < listIndent) listIndent = 0;
    const continuationIndent = !list && listIndent > 0 && body.startsWith(" ".repeat(listIndent))
      ? listIndent
      : 0;
    const markerBody = continuationIndent ? body.slice(continuationIndent) : list ? list[2] : body;
    const marker = /^ {0,3}(\x60{3,}|~{3,})([\s\S]*)$/.exec(markerBody);
    if (!marker || (marker[1][0] === "\x60" && marker[2].includes("\x60"))) continue;
    fence = marker[1];
    indent = list ? list[1].length : continuationIndent;
    quote = quotePrefix;
  }
  return fence ? text + "\n" + quote + " ".repeat(indent) + fence : text;
}

export function formatConversationMarkdown(
  session: MarkdownSession,
  turns: readonly MarkdownTurn[],
  labels: MarkdownLabels,
): string {
  const sections = [
    "# " + inlineText(markdownTitle(session, labels.untitled)),
    "- **" + labels.engine + "** " + inlineText(session.engine) + "\n" +
      "- **" + labels.workspace + "** " + (inlineText(session.workspacePath) || "—") + "\n" +
      "- **" + labels.timestamp + "** " + isoTimestamp(session, turns),
  ];

  let lastRole: MarkdownTurn["role"] | undefined;
  for (const turn of turns) {
    if (turn.role === "user" || turn.role !== lastRole) sections.push("## " + labels[turn.role]);
    if (turn.text.trim()) sections.push(containFence(turn.text));
    if (turn.imageCount) sections.push("_" + labels.images(turn.imageCount) + "_");
    lastRole = turn.role;
  }
  return sections.join("\n\n") + "\n";
}
