import { parse, postprocess, preprocess } from "micromark";
import { closeOpenFence } from "./export-markdown-blocks";
import type { Message, SessionMeta } from "@/lib/ipc";
import { isCompactCommandRow, isResumeNudgeRow } from "./internal-rows";
import { isFramedAgentBlock, stripAgentBlock, stripAgentBlockTitle } from "./components/agent-block";

export const MAX_EXPORT_BYTES = 32 * 1024 * 1024;

export type MarkdownSession = Pick<SessionMeta, "engine" | "sessionId" | "workspacePath"> &
  Partial<Pick<SessionMeta, "title" | "customTitle" | "createdAt" | "updatedAt" | "fileMtimeMs" | "filePath" | "remote" | "remotePath">>;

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
  /** Public identity only. Private bot instructions never enter a turn. */
  agentName?: string;
}

const LEADING_CONTEXT = /^\s*(?:# AGENTS\.md instructions(?: for [^\n]*)?[ \t]*\n\s*(?=<INSTRUCTIONS>))?<(INSTRUCTIONS|environment_context|agents-instructions|user_instructions|skill|recommended_plugins|user_info|system-reminder|ide_selection|opened_file|workspace_path|image_files)>/;
const USER_QUERY = /^\s*<user_query>([\s\S]*)<\/user_query>\s*$/;
const INTERNAL_TAIL = /^(?:\[CCGUI internal (?:system|request)-tail\]|<!-- ccgui:(?:agy|kimi|minimax)-image-attachments -->)[ \t]*$/;

function trimBlankLines(text: string): string {
  // Avoid repeatedly matching the entire suffix of a long run of blank lines.
  let start = 0;
  let end = text.length;
  while (start < end) {
    const next = text.indexOf("\n", start);
    if (next === -1 || /[^ \t]/.test(text.slice(start, next))) break;
    start = next + 1;
  }
  while (end > start) {
    const prev = text.lastIndexOf("\n", end - 1);
    if (prev < start || /[^ \t]/.test(text.slice(prev + 1, end))) break;
    end = prev;
  }
  return text.slice(start, end);
}

function visibleUserText(text: string): string {
  // Context tags can nest. Keep incomplete examples verbatim.
  for (;;) {
    const tag = LEADING_CONTEXT.exec(text)?.[1];
    if (!tag) break;
    let depth = 0;
    let end = 0;
    for (const token of text.matchAll(new RegExp("</?" + tag + ">", "g"))) {
      depth += token[0][1] === "/" ? -1 : 1;
      if (depth === 0) {
        end = token.index + token[0].length;
        break;
      }
    }
    if (!end) break;
    text = text.slice(end);
  }

  text = USER_QUERY.exec(text)?.[1] ?? text;
  if (text.includes("[CCGUI internal ") || text.includes("<!-- ccgui:")) {
    const code = markdownBlocks(text).code;
    const lines = text.split("\n");
    let offset = 0;
    let block = 0;
    for (const [index, line] of lines.entries()) {
      while (block < code.length && offset >= code[block].end) block++;
      if (INTERNAL_TAIL.test(line) && (!index || !lines[index - 1].trim())
        && (!code[block] || offset < code[block].start)) {
        text = text.slice(0, offset);
        break;
      }
      offset += line.length + 1;
    }
  }
  return trimBlankLines(USER_QUERY.exec(text)?.[1] ?? text);
}

/** Quick snapshots already have native provenance checks. Only the configurable
 * dialog can also contain legacy in-memory rows without hostAppendedBot. */
export function exportUserContent(message: Message, allowLegacyLive = false) {
  const text = message.text.replace(/\r\n?/g, "\n");
  const legacy = allowLegacyLive && message.hostAppendedBot === undefined;
  const stripped = message.hostAppendedBot || ((message.agentBadge || legacy) && isFramedAgentBlock(text))
    ? stripAgentBlock(text)
    : { text };
  return {
    text: visibleUserText(stripped.text),
    agentName: message.agentBadge?.name ?? stripped.agentName,
  };
}

/** Keep only user-visible conversation content. Tool results, reasoning and
 * status rows may carry private instructions, JSON or image bytes. */
export function markdownTurn(message: Message): MarkdownTurn | null {
  if (message.role !== "user" && message.role !== "assistant") return null;
  const { text, agentName } = message.role === "user"
    ? exportUserContent(message)
    : { text: trimBlankLines(message.text.replace(/\r\n?/g, "\n")), agentName: undefined };
  if (isCompactCommandRow({ role: message.role, text }) || isResumeNudgeRow({ role: message.role, text })) return null;
  const imageCount = message.imageCount ?? message.images?.length ?? 0;
  if (!text.trim() && !(imageCount > 0)) return null;
  return { role: message.role, text, ts: message.ts, imageCount, ...(agentName && { agentName }) };
}

export function markdownTitle(session: MarkdownSession, fallback: string): string {
  return session.customTitle?.trim() || stripAgentBlockTitle(session.title ?? "").trim() || fallback;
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

export function inlineText(text: string, heading = false): string {
  const flat = text.replace(/[\r\n]+/g, " ");
  // Interior hashes in a custom title are plain text. Only a trailing run
  // after whitespace can act as an optional ATX heading closer.
  const escaped = flat.replace(/[\\`*_{}\[\]<>~&$]/g, "\\$&");
  return heading ? escaped.replace(/(^|\s)(#+)$/, "$1\\$2") : escaped.replace(/#/g, "\\#");
}

function isoTimestamp(session: MarkdownSession, turns: readonly MarkdownTurn[]): string {
  for (const value of [session.createdAt, turns.find((turn) => turn.ts)?.ts, session.updatedAt, session.fileMtimeMs]) {
    if (!value) continue;
    const date = new Date(typeof value === "string" && /^\d+$/.test(value) ? Number(value) : value);
    if (Number.isFinite(date.getTime())) return date.toISOString();
  }
  return "—";
}

// Use the same CommonMark tokenizer as the renderer. Tabs, nested containers
// and Unicode separators need identical treatment in both export passes.
function markdownBlocks(text: string) {
  const code: { start: number; end: number }[] = [];
  let close = "";
  if (!/(?:\x60{3}|~{3}|<(?:[!?]|script|pre|style|textarea))/i.test(text)) return { code, close };
  // A turn starts after a heading or blank line in the exported document.
  // Consume the preprocessor's document start separately so it won't strip
  // a literal U+FEFF from the turn and shift every source offset by one.
  const chunks = preprocess();
  chunks("\n");
  const events = postprocess(parse().document().write(chunks(text, undefined, true)));
  let finalFence = false;
  for (const [direction, token] of events) {
    if (direction !== "enter") continue;
    const start = token.start.offset;
    const end = token.end.offset;
    if (token.type === "codeFenced" || token.type === "codeIndented") {
      code.push({ start, end });
      finalFence = token.type === "codeFenced" && end === text.length;
    } else if (token.type === "codeFencedFenceSequence" && finalFence) {
      // A second fence sequence means the block already has a closer.
      const prefix = text.slice(text.lastIndexOf("\n", start - 1) + 1, start);
      close = close ? "" : prefix.replace(/[^>\t ]/g, " ") + text.slice(start, end);
    } else if (token.type === "htmlFlow" && end === text.length) {
      // Raw HTML types 1–5 continue across blank lines. End them before
      // the next heading, leaving complete blocks byte-for-byte alone.
      const html = text.slice(start, end);
      const tag = /^<(script|pre|style|textarea)(?=[\t >\n]|$)/i.exec(html);
      const terminator = tag ? "</" + tag[1] + ">"
        : html.startsWith("<!--") ? "-->"
        : html.startsWith("<?") ? "?>"
        : html.startsWith("<![CDATA[") ? "]]>"
        : /^<![a-z]/i.test(html) ? ">" : "";
      if (terminator && !html.toLowerCase().includes(terminator.toLowerCase())) {
        const prefix = text.slice(text.lastIndexOf("\n", start - 1) + 1, start);
        close = prefix.replace(/[^>\t ]/g, " ") + terminator;
      }
    }
  }
  return { code, close };
}

function containFence(text: string): string {
  const { close } = markdownBlocks(text);
  return close ? text + "\n" + close : text;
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
  for (const [index, turn] of turns.entries()) {
    if (turn.role === "user" || turn.role !== lastRole) {
      const suffix = turn.role === "user" && turn.agentName
        ? ` · *@${inlineText(turn.agentName)}*`
        : "";
      sections.push("## " + labels[turn.role] + suffix);
    }
    if (turn.text.trim()) {
      const body = containFence(turn.text);
      sections.push(body.includes("]:") || body.includes("$$") ? closeOpenFence(body, index) : body);
    }
    if (turn.imageCount) sections.push("_" + labels.images(turn.imageCount) + "_");
    lastRole = turn.role;
  }
  return sections.join("\n\n") + "\n";
}
