import { t } from "i18next";
import {
  isExportTargetStreaming,
  resolveExportSnapshot,
  resolveExportTarget,
} from "./export-target";
import { engineDisplayName } from "@/components/application/ai-chat/session-engine-filter";
import { AGENT_STATUS_ROLE, ipc, type Message, type SessionMeta } from "@/lib/ipc";
import { isWeb } from "@/lib/platform";
import { readStoredJson, writeStored } from "@/lib/storage";
import { stripAgentBlockTitle } from "./components/agent-block";
import { conversationTurnSummary, stripUserEnvelopes } from "./components/conversation-toc";
import { isCompactCommandRow, isCompactSummaryRow, isResumeNudgeRow } from "./internal-rows";
import { useChatStore } from "./store";
import { sameToolValue } from "./store/stream";

export { stripUserEnvelopes };

export const EXPORT_MARKDOWN_PREFS_KEY = "ccgui-next.exportMarkdownPrefs:v1";

/** Upper bound for a single tool payload (args or result) so a huge file dump
 *  does not turn a shareable Markdown transcript into a tens-of-MB file. */
export const MAX_TOOL_PAYLOAD_CHARS = 10_000;

export interface ExportMarkdownOptions {
  includeThinking: boolean;
  includeTools: boolean;
}

export const DEFAULT_EXPORT_MARKDOWN_OPTIONS: ExportMarkdownOptions = {
  includeThinking: false,
  includeTools: false,
};

export interface ExportMarkdownLabels {
  untitledSession: string;
  metaEngine: string;
  metaWorkspace: string;
  metaSessionId: string;
  metaExportedAt: string;
  roleUser: string;
  roleAssistant: string;
  thinkingSummary: string;
  toolSummary: (name: string, path?: string | null) => string;
  toolArgsLabel: string;
  toolResultLabel: string;
  toolOutputTruncated: (omittedChars: number) => string;
  attachedImages: (count: number) => string;
  compactedMarker: string;
}

export interface FormattedSessionMarkdown {
  markdown: string;
  exportedCount: number;
}

export type SaveMarkdownResult =
  | { status: "saved"; path: string }
  | { status: "downloaded"; filename: string }
  | { status: "cancelled" };

const WINDOWS_RESERVED_NAME = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i;
const IGNORED_ROLES = new Set([AGENT_STATUS_ROLE, "grant", "question", "plan_review"]);

export function readExportMarkdownPrefs(): ExportMarkdownOptions {
  return (
    readStoredJson<ExportMarkdownOptions>(EXPORT_MARKDOWN_PREFS_KEY, (value) => {
      if (!value || typeof value !== "object" || Array.isArray(value)) return null;
      const record = value as Partial<ExportMarkdownOptions>;
      return {
        includeThinking: record.includeThinking === true,
        includeTools: record.includeTools === true,
      };
    }) ?? { ...DEFAULT_EXPORT_MARKDOWN_OPTIONS }
  );
}

export function writeExportMarkdownPrefs(options: ExportMarkdownOptions): void {
  writeStored(
    EXPORT_MARKDOWN_PREFS_KEY,
    JSON.stringify({
      includeThinking: Boolean(options.includeThinking),
      includeTools: Boolean(options.includeTools),
    }),
  );
}

/** Extract only the final directory name so sharing a transcript does not leak
 *  the user's local home directory path. */
export function workspaceDisplayName(workspacePath: string): string {
  const trimmed = workspacePath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) ?? trimmed;
}

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

function formatDateStamp(date: Date): string {
  return `${date.getFullYear()}${pad2(date.getMonth() + 1)}${pad2(date.getDate())}`;
}

function formatDateTime(date: Date): string {
  return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
}

function formatMessageTime(ts: string | null | undefined): string | null {
  if (!ts) return null;
  const parsed = new Date(/^\d+$/.test(ts) ? Number(ts) : Date.parse(ts));
  if (Number.isNaN(parsed.getTime())) return null;
  return formatDateTime(parsed);
}

function sanitizeFilenameBase(raw: string): string {
  const cleaned = raw
    .replace(/[\\/:*?"<>|\x00-\x1f]/g, "-")
    .replace(/\s+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^[.-]+|[.-]+$/g, "");
  const bounded = Array.from(cleaned).slice(0, 60).join("").replace(/[.-]+$/g, "");
  if (!bounded || WINDOWS_RESERVED_NAME.test(bounded.split(".")[0].trimEnd())) return "";
  return bounded;
}

export function exportTitle(session: Pick<SessionMeta, "title" | "customTitle">, fallback: string) {
  if (session.customTitle?.trim()) return session.customTitle.trim();
  return conversationTurnSummary(stripAgentBlockTitle(session.title)) || fallback;
}

const THEMATIC_BREAK_RE = /^([-*_])(?:[ \t]*\1){2,}[ \t]*$/;
const ATX_HEADING_RE = /^#{1,6}(?:[ \t]|$)/;
const SETEXT_UNDERLINE_RE = /^(?:=+|-+)[ \t]*$/;
const LIST_MARKER_RE = /^([-*+]|\d{1,9}[.)])(?:([ \t]+)(.*)|$)/;
const FENCE_RE = /^(`{3,}|~{3,})(.*)$/;
const HTML_TYPE1_OPEN_RE = /^<(?:pre|script|style|textarea)(?:[ \t>]|$)/i;
const HTML_TYPE1_CLOSE_RE = /<\/(?:pre|script|style|textarea)>/i;
const HTML_TYPE6_OPEN_RE =
  /^<\/?(?:address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset|h1|h2|h3|h4|h5|h6|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul)(?:[ \t]|\/?>|$)/i;
const HTML_TYPE7_OPEN_RE =
  /^(?:<[A-Za-z][A-Za-z0-9-]*(?:\s+[A-Za-z_:][A-Za-z0-9_.:-]*(?:\s*=\s*(?:[^\s"'=<>`]+|'[^']*'|"[^"]*"))?)*\s*\/?>|<\/[A-Za-z][A-Za-z0-9-]*\s*>)[ \t]*$/;

/** Advance column-aware leading whitespace. When `limitCols` is given, stop once
 *  that column is reached, expanding any partially-consumed tab into remaining
 *  spaces (CommonMark §2.2). */
function advanceLeadingColumns(
  text: string,
  startCol: number,
  limitCols?: number,
): { spaces: number; endCol: number; rest: string } {
  let col = startCol;
  let i = 0;
  while (i < text.length && (limitCols === undefined || col < limitCols)) {
    const ch = text[i];
    if (ch === " ") {
      col += 1;
      i += 1;
    } else if (ch === "\t") {
      const next = col + (4 - (col % 4));
      if (limitCols !== undefined && next > limitCols) {
        return {
          spaces: limitCols - startCol,
          endCol: limitCols,
          rest: " ".repeat(next - limitCols) + text.slice(i + 1),
        };
      }
      col = next;
      i += 1;
    } else {
      break;
    }
  }
  return { spaces: col - startCol, endCol: col, rest: text.slice(i) };
}

function matchOpenFence(rest: string): string | null {
  const match = FENCE_RE.exec(rest);
  if (!match) return null;
  const [, run, info] = match;
  return run[0] === "`" && info.includes("`") ? null : run;
}

function isClosingFence(rest: string, openFence: string): boolean {
  const match = FENCE_RE.exec(rest);
  if (!match) return false;
  const [, run, tail] = match;
  return run[0] === openFence[0] && run.length >= openFence.length && !tail.trim();
}

/** Match CommonMark §4.6 HTML block opener; returns the line-matching end
 *  pattern, or `null` when the block closes on the next blank line. */
function matchHtmlBlockStart(rest: string, inParagraph: boolean): RegExp | null | undefined {
  if (!rest.startsWith("<")) return undefined;
  if (HTML_TYPE1_OPEN_RE.test(rest)) return HTML_TYPE1_CLOSE_RE;
  if (rest.startsWith("<!--")) return /-->/;
  if (rest.startsWith("<?")) return /\?>/;
  if (/^<![A-Za-z]/.test(rest)) return />/;
  if (rest.startsWith("<![CDATA[")) return /\]\]>/;
  if (HTML_TYPE6_OPEN_RE.test(rest)) return null;
  if (!inParagraph && HTML_TYPE7_OPEN_RE.test(rest)) return null;
  return undefined;
}

function canStartListItem(
  marker: string,
  after: string,
  restricted: boolean,
  exitingContainer: boolean,
): boolean {
  if (exitingContainer) return true;
  if (restricted && /^\d/.test(marker) && !/^1[.)]$/.test(marker)) return false;
  return !(restricted && !after.trim());
}

function canInterruptParagraph(
  lead: { spaces: number; rest: string },
  exitingContainer: boolean,
): boolean {
  if (lead.spaces > 3) return false;
  const { rest } = lead;
  if (
    rest.startsWith(">") ||
    ATX_HEADING_RE.test(rest) ||
    THEMATIC_BREAK_RE.test(rest) ||
    matchOpenFence(rest) !== null ||
    matchHtmlBlockStart(rest, true) !== undefined
  ) {
    return true;
  }
  const match = LIST_MARKER_RE.exec(rest);
  if (!match) return false;
  const [, marker, , after = ""] = match;
  return canStartListItem(marker, after, true, exitingContainer);
}

function quoteLineStartsParagraph(
  afterGt: string,
  gtEndCol: number,
  prevQuoteFence: string,
): { para: boolean; fence: string } {
  const afterOptSpace = advanceLeadingColumns(afterGt, gtEndCol, gtEndCol + 1);
  let col = afterOptSpace.endCol;
  let lead = advanceLeadingColumns(afterOptSpace.rest, col);
  if (prevQuoteFence) {
    return lead.spaces <= 3 && isClosingFence(lead.rest, prevQuoteFence)
      ? { para: false, fence: "" }
      : { para: false, fence: prevQuoteFence };
  }
  while (lead.spaces <= 3) {
    if (lead.rest.startsWith(">")) {
      const nextGtCol = lead.endCol + 1;
      const stripped = advanceLeadingColumns(lead.rest.slice(1), nextGtCol, nextGtCol + 1);
      col = stripped.endCol;
      lead = advanceLeadingColumns(stripped.rest, col);
      continue;
    }
    if (!THEMATIC_BREAK_RE.test(lead.rest)) {
      const listMatch = LIST_MARKER_RE.exec(lead.rest);
      if (listMatch) {
        const [, marker, ws = "", after = ""] = listMatch;
        const afterMarkerCol = lead.endCol + marker.length;
        const wsMeasure = advanceLeadingColumns(ws, afterMarkerCol);
        const isEmpty = !after.trim();
        const extra = isEmpty || wsMeasure.spaces >= 5 ? 1 : wsMeasure.spaces;
        col = afterMarkerCol + extra;
        const rem = isEmpty
          ? ""
          : (wsMeasure.spaces >= 5 ? " ".repeat(wsMeasure.spaces - 1) : "") + after;
        lead = advanceLeadingColumns(rem, col);
        if (isEmpty) break;
        continue;
      }
    }
    break;
  }
  if (!lead.rest || lead.spaces >= 4) return { para: false, fence: "" };
  const open = matchOpenFence(lead.rest);
  if (open) return { para: false, fence: open };
  if (
    ATX_HEADING_RE.test(lead.rest) ||
    THEMATIC_BREAK_RE.test(lead.rest) ||
    matchHtmlBlockStart(lead.rest, false) !== undefined
  ) {
    return { para: false, fence: "" };
  }
  return { para: true, fence: "" };
}

/** Close only an unclosed top-level code fence that would swallow subsequent
 *  `\n\n---\n\n## Role` turn separators. Fences inside list items, blockquotes,
 *  or HTML blocks do not open a leaking top-level fence, so we track container
 *  nesting and HTML blocks to avoid corrupting valid Markdown (e.g.
 *  `- \`\`\`js\n  ...\n  \`\`\`` or `<pre>\n\`\`\`js\n</pre>`). */
export function closeOpenFence(text: string): string {
  if (!text.includes("```") && !text.includes("~~~")) return text;

  let topFence = "";
  let containerFence: { depth: number; fence: string } | null = null;
  let htmlBlock: { depth: number; endRe: RegExp | null } | null = null;
  const listStack: Array<{ contentIndent: number; emptyOnly: boolean }> = [];
  let inParagraph = false;
  let inIndented = false;
  let inQuotePara = false;
  let quoteFence = "";

  for (const line of text.split(/\r?\n/)) {
    if (topFence) {
      const { spaces, rest } = advanceLeadingColumns(line, 0);
      if (spaces <= 3 && isClosingFence(rest, topFence)) {
        topFence = "";
      }
      continue;
    }

    if (htmlBlock && htmlBlock.depth === 0) {
      if (htmlBlock.endRe === null) {
        if (!line.trim()) htmlBlock = null;
        continue;
      }
      if (htmlBlock.endRe.test(line)) htmlBlock = null;
      continue;
    }

    if (!line.trim()) {
      inParagraph = false;
      inQuotePara = false;
      quoteFence = "";
      if (htmlBlock && htmlBlock.endRe === null) htmlBlock = null;
      if (!containerFence && !htmlBlock) {
        while (listStack.length > 0 && listStack[listStack.length - 1].emptyOnly) {
          listStack.pop();
        }
      }
      continue;
    }

    const totalIndent = advanceLeadingColumns(line, 0).spaces;
    let keep = listStack.length;
    while (keep > 0 && totalIndent < listStack[keep - 1].contentIndent) keep -= 1;
    const hasSiblingList = keep < listStack.length;

    if ((inParagraph || inQuotePara) && !containerFence && !htmlBlock && hasSiblingList) {
      const base = keep > 0 ? listStack[keep - 1].contentIndent : 0;
      const slicedLead = advanceLeadingColumns(advanceLeadingColumns(line, 0, base).rest, base);
      if (!canInterruptParagraph(slicedLead, true)) {
        continue;
      }
    }

    listStack.length = keep;
    if (containerFence && listStack.length < containerFence.depth) {
      containerFence = null;
    }
    if (htmlBlock && listStack.length < htmlBlock.depth) {
      htmlBlock = null;
    }
    if (hasSiblingList) {
      inParagraph = false;
      inIndented = false;
      inQuotePara = false;
      quoteFence = "";
    }

    let baseCol = listStack.length > 0 ? listStack[listStack.length - 1].contentIndent : 0;
    const consumed = advanceLeadingColumns(line, 0, baseCol).rest;
    let lead = advanceLeadingColumns(consumed, baseCol);

    if (htmlBlock) {
      if (htmlBlock.endRe !== null && htmlBlock.endRe.test(consumed)) {
        htmlBlock = null;
      }
      continue;
    }

    if (containerFence) {
      if (lead.spaces <= 3 && isClosingFence(lead.rest, containerFence.fence)) {
        containerFence = null;
      }
      continue;
    }

    const prevIndented = inIndented;
    inIndented = false;

    if (inParagraph && lead.spaces <= 3 && SETEXT_UNDERLINE_RE.test(lead.rest)) {
      inParagraph = false;
      continue;
    }

    if (inQuotePara && !canInterruptParagraph(lead, true)) {
      continue;
    }

    let openedList = false;
    let exitingContainer = hasSiblingList || inQuotePara;
    while (lead.spaces <= 3 && !THEMATIC_BREAK_RE.test(lead.rest)) {
      const markerMatch = LIST_MARKER_RE.exec(lead.rest);
      if (!markerMatch) break;
      const [, marker, ws = "", after = ""] = markerMatch;
      if (!canStartListItem(marker, after, inParagraph || prevIndented, exitingContainer)) break;
      const afterMarkerCol = lead.endCol + marker.length;
      const wsMeasure = advanceLeadingColumns(ws, afterMarkerCol);
      const isEmpty = !after.trim();
      const extraSpaces = isEmpty || wsMeasure.spaces >= 5 ? 1 : wsMeasure.spaces;
      const contentIndent = afterMarkerCol + extraSpaces;
      listStack.push({ contentIndent, emptyOnly: isEmpty });
      openedList = true;
      exitingContainer = false;
      inParagraph = false;
      inQuotePara = false;
      quoteFence = "";
      baseCol = contentIndent;
      const remaining = isEmpty
        ? ""
        : (wsMeasure.spaces >= 5 ? " ".repeat(wsMeasure.spaces - 1) : "") + after;
      lead = advanceLeadingColumns(remaining, baseCol);
      if (isEmpty) break;
    }

    if (lead.spaces <= 3 && lead.rest.startsWith(">")) {
      if (listStack.length > 0) listStack[listStack.length - 1].emptyOnly = false;
      inParagraph = false;
      const q = quoteLineStartsParagraph(lead.rest.slice(1), lead.endCol + 1, quoteFence);
      inQuotePara = q.para;
      quoteFence = q.fence;
      continue;
    }

    inQuotePara = false;
    quoteFence = "";

    if (lead.spaces <= 3) {
      const htmlEnd = matchHtmlBlockStart(lead.rest, inParagraph);
      if (htmlEnd !== undefined) {
        if (listStack.length > 0) listStack[listStack.length - 1].emptyOnly = false;
        inParagraph = false;
        if (htmlEnd === null || !htmlEnd.test(lead.rest)) {
          htmlBlock = { depth: listStack.length, endRe: htmlEnd };
        }
        continue;
      }
    }

    if (lead.spaces <= 3 && (ATX_HEADING_RE.test(lead.rest) || THEMATIC_BREAK_RE.test(lead.rest))) {
      if (listStack.length > 0) listStack[listStack.length - 1].emptyOnly = false;
      inParagraph = false;
      continue;
    }

    if (lead.spaces <= 3) {
      const open = matchOpenFence(lead.rest);
      if (open) {
        if (listStack.length > 0) {
          listStack[listStack.length - 1].emptyOnly = false;
          containerFence = { depth: listStack.length, fence: open };
        } else {
          topFence = open;
        }
        inParagraph = false;
        continue;
      }
    }

    if (listStack.length > 0 && !openedList) {
      listStack[listStack.length - 1].emptyOnly = false;
    }
    if (lead.spaces >= 4 && !inParagraph) {
      inIndented = true;
    } else {
      inParagraph = Boolean(lead.rest);
    }
  }

  if (!topFence) return text;
  return `${text.endsWith("\n") ? text : `${text}\n`}${topFence}`;
}

export function buildExportFilename(
  session: Pick<SessionMeta, "sessionId" | "title" | "customTitle">,
  now = new Date(),
): string {
  const titleBase = sanitizeFilenameBase(exportTitle(session, ""));
  const idFallback = sanitizeFilenameBase(session.sessionId.slice(0, 8));
  const base = titleBase || (idFallback ? `session-${idFallback}` : "session");
  return `${base}-${formatDateStamp(now)}.md`;
}

export function escapeHtmlText(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

/** Wrap content in a Markdown code fence long enough that any backtick runs
 *  inside `content` cannot close the fence prematurely. */
export function fencedCodeBlock(content: string, lang = ""): string {
  let maxRun = 0;
  for (const match of content.matchAll(/`+/g)) {
    if (match[0].length > maxRun) maxRun = match[0].length;
  }
  const fence = "`".repeat(Math.max(3, maxRun + 1));
  const normalized = content.replace(/\r\n/g, "\n");
  const body = normalized.endsWith("\n") ? normalized : `${normalized}\n`;
  return `${fence}${lang}\n${body}${fence}`;
}

function stringifyToolPayload(value: unknown): { text: string; lang: string } | null {
  if (value === undefined || value === null) return null;
  let raw: string;
  let lang = "";
  if (typeof value === "string") {
    raw = value;
  } else {
    try {
      raw = JSON.stringify(value, null, 2);
      lang = "json";
    } catch {
      raw = String(value);
    }
  }
  const trimmed = raw.trim();
  return trimmed ? { text: trimmed, lang } : null;
}

function serializeToolPayload(
  value: unknown,
  labels: Pick<ExportMarkdownLabels, "toolOutputTruncated">,
  omittedByHost = 0,
  langOverride = "",
): { text: string; lang: string } | null {
  if (value === undefined || value === null) return null;
  if (omittedByHost > 0 && typeof value === "string") {
    // The host already trimmed before slicing to MAX_TOOL_PAYLOAD_CHARS; keep
    // trailing whitespace inside the prefix intact so desktop and web match.
    if (!value.trim()) return null;
    return {
      text: `${value}\n\n... (${labels.toolOutputTruncated(omittedByHost)})`,
      lang: langOverride,
    };
  }
  const formatted = stringifyToolPayload(value);
  if (!formatted) return null;
  const chars = Array.from(formatted.text);
  if (!omittedByHost && chars.length <= MAX_TOOL_PAYLOAD_CHARS) {
    return formatted;
  }
  const omitted = omittedByHost || chars.length - MAX_TOOL_PAYLOAD_CHARS;
  return {
    text: `${chars.slice(0, MAX_TOOL_PAYLOAD_CHARS).join("")}\n\n... (${labels.toolOutputTruncated(omitted)})`,
    lang: langOverride || formatted.lang,
  };
}

function renderThinkingDetails(text: string, summaryLabel: string): string {
  const safeSummary = escapeHtmlText(summaryLabel);
  // Neutralize literal closing tags inside reasoning text so they cannot close
  // the outer collapsible block early and spill into subsequent turns.
  const safeBody = closeOpenFence(text).replace(/<\/details\s*>/gi, "&lt;/details&gt;");
  return `<details>\n<summary>${safeSummary}</summary>\n\n${safeBody}\n\n</details>`;
}

function renderToolDetails(message: Message, labels: ExportMarkdownLabels): string {
  const name = message.text.trim() || "tool";
  const summary = escapeHtmlText(labels.toolSummary(name, message.path));
  const blocks: string[] = [];
  const argsBlock = serializeToolPayload(
    message.args,
    labels,
    message.argsOmitted,
    message.argsLang,
  );
  if (argsBlock) {
    blocks.push(`**${labels.toolArgsLabel}**\n\n${fencedCodeBlock(argsBlock.text, argsBlock.lang)}`);
  }
  const resultBlock = serializeToolPayload(
    message.result,
    labels,
    message.resultOmitted,
    message.resultLang,
  );
  if (resultBlock) {
    blocks.push(`**${labels.toolResultLabel}**\n\n${fencedCodeBlock(resultBlock.text, resultBlock.lang)}`);
  }
  if (blocks.length === 0) {
    return `<details>\n<summary>${summary}</summary>\n</details>`;
  }
  return `<details>\n<summary>${summary}</summary>\n\n${blocks.join("\n\n")}\n\n</details>`;
}

type AssistantPart =
  | { kind: "thinking"; text: string }
  | { kind: "tool"; message: Message }
  | { kind: "text"; text: string };

type ExportSection =
  | { kind: "user"; text: string; agentName?: string; imageCount: number; ts: string | null }
  | { kind: "assistant"; parts: AssistantPart[]; ts: string | null; model: string | null }
  | { kind: "compaction" };

/** Format a session's messages into a clean, shareable Markdown document. */
export function formatSessionMarkdown(
  session: Pick<SessionMeta, "engine" | "sessionId" | "workspacePath" | "title" | "customTitle" | "model">,
  messages: readonly Message[],
  options: ExportMarkdownOptions,
  labels: ExportMarkdownLabels,
  now = new Date(),
): FormattedSessionMarkdown {
  const sections: ExportSection[] = [];
  let exportedCount = 0;

  const ensureAssistantSection = (message: Message): Extract<ExportSection, { kind: "assistant" }> => {
    const last = sections.at(-1);
    if (last && last.kind === "assistant") {
      if (!last.ts && message.ts) last.ts = message.ts;
      if (message.model) last.model = message.model;
      return last;
    }
    const created: Extract<ExportSection, { kind: "assistant" }> = {
      kind: "assistant",
      parts: [],
      ts: message.ts ?? null,
      model: message.model ?? null,
    };
    sections.push(created);
    return created;
  };

  for (const message of messages) {
    if (IGNORED_ROLES.has(message.role)) continue;
    if (isCompactCommandRow(message) || isResumeNudgeRow(message)) continue;

    if (isCompactSummaryRow(message)) {
      if (sections.at(-1)?.kind !== "compaction") {
        sections.push({ kind: "compaction" });
      }
      continue;
    }

    if (message.role === "user") {
      const stripped = stripUserEnvelopes(message.text);
      const imageCount = message.images?.length ?? 0;
      if (!stripped.text && imageCount === 0) continue;
      sections.push({
        kind: "user",
        text: closeOpenFence(stripped.text),
        agentName: stripped.agentName,
        imageCount,
        ts: message.ts ?? null,
      });
      exportedCount += 1;
      continue;
    }

    if (message.role === "thinking") {
      if (!options.includeThinking) continue;
      if (!message.text.trim()) continue;
      const trimmed = message.text.trimEnd();
      const section = ensureAssistantSection(message);
      const prevPart = section.parts.at(-1);
      if (prevPart && prevPart.kind === "thinking") {
        prevPart.text = `${prevPart.text}\n\n${trimmed}`;
      } else {
        section.parts.push({ kind: "thinking", text: trimmed });
      }
      exportedCount += 1;
      continue;
    }

    if (message.role === "tool") {
      if (!options.includeTools) continue;
      const section = ensureAssistantSection(message);
      section.parts.push({ kind: "tool", message });
      exportedCount += 1;
      continue;
    }

    if (message.role === "assistant") {
      if (!message.text.trim()) continue;
      const trimmed = message.text.trimEnd();
      const section = ensureAssistantSection(message);
      section.parts.push({ kind: "text", text: closeOpenFence(trimmed) });
      exportedCount += 1;
    }
  }

  if (exportedCount === 0) {
    return { markdown: "", exportedCount: 0 };
  }

  const title = exportTitle(session, labels.untitledSession);
  const workspaceName = workspaceDisplayName(session.workspacePath);
  const headerLines: string[] = [
    `# ${title}`,
    "",
    `- **${labels.metaEngine}**: ${engineDisplayName(session.engine)}`,
  ];
  if (workspaceName) {
    headerLines.push(`- **${labels.metaWorkspace}**: \`${workspaceName}\``);
  }
  if (session.sessionId) {
    headerLines.push(`- **${labels.metaSessionId}**: \`${session.sessionId}\``);
  }
  headerLines.push(`- **${labels.metaExportedAt}**: ${formatDateTime(now)}`);

  const renderedSections: string[] = [headerLines.join("\n")];

  for (const section of sections) {
    if (section.kind === "compaction") {
      renderedSections.push(`> *${labels.compactedMarker}*`);
      continue;
    }

    if (section.kind === "user") {
      const metaBits: string[] = [];
      if (section.agentName) metaBits.push(`@${section.agentName}`);
      const time = formatMessageTime(section.ts);
      if (time) metaBits.push(time);
      const heading =
        metaBits.length > 0
          ? `## ${labels.roleUser} · *${metaBits.join(" · ")}*`
          : `## ${labels.roleUser}`;
      const bodyParts: string[] = [];
      if (section.text) bodyParts.push(section.text);
      if (section.imageCount > 0) {
        bodyParts.push(`*${labels.attachedImages(section.imageCount)}*`);
      }
      renderedSections.push(`${heading}\n\n${bodyParts.join("\n\n")}`);
      continue;
    }

    const metaBits: string[] = [];
    if (section.model) metaBits.push(section.model);
    const time = formatMessageTime(section.ts);
    if (time) metaBits.push(time);
    const heading =
      metaBits.length > 0
        ? `## ${labels.roleAssistant} · *${metaBits.join(" · ")}*`
        : `## ${labels.roleAssistant}`;
    const partStrings = section.parts.map((part) => {
      if (part.kind === "thinking") {
        return renderThinkingDetails(part.text, labels.thinkingSummary);
      }
      if (part.kind === "tool") {
        return renderToolDetails(part.message, labels);
      }
      return part.text;
    });
    renderedSections.push(`${heading}\n\n${partStrings.join("\n\n")}`);
  }

  return {
    markdown: `${renderedSections.join("\n\n---\n\n")}\n`,
    exportedCount,
  };
}

/** Observed turns can arrive without their prompt (another client sent it). */
function missingPrompt(messages: Message[]) {
  let turn: number | undefined;
  for (const message of messages) {
    if (message.role === "user") turn = message.observedTurn;
    else if (message.observedTurn !== undefined && message.observedTurn !== turn) return true;
  }
  return false;
}

function sameOrTruncatedToolPayload(
  savedValue: unknown,
  liveValue: unknown,
  omittedByHost?: number,
): boolean {
  if (!omittedByHost) return sameToolValue(savedValue, liveValue);
  if (typeof savedValue !== "string") return false;
  const liveFormatted = stringifyToolPayload(liveValue);
  if (!liveFormatted) return false;
  const liveChars = Array.from(liveFormatted.text);
  return (
    liveChars.length === MAX_TOOL_PAYLOAD_CHARS + omittedByHost &&
    liveChars.slice(0, MAX_TOOL_PAYLOAD_CHARS).join("") === savedValue
  );
}

function sameLiveRow(savedRow: Message, liveRow: Message, allowGrowth: boolean): boolean {
  if (savedRow.role !== liveRow.role) return false;
  if (savedRow.role === "user") {
    return (
      savedRow.text === liveRow.text &&
      (savedRow.images?.length ?? 0) === (liveRow.images?.length ?? 0)
    );
  }
  if (savedRow.role === "tool") {
    if (savedRow.text !== liveRow.text) return false;
    if (savedRow.toolCallId && liveRow.toolCallId) {
      if (savedRow.toolCallId !== liveRow.toolCallId) return false;
    } else if (
      (savedRow.path ?? null) !== (liveRow.path ?? null) ||
      !sameOrTruncatedToolPayload(savedRow.args, liveRow.args, savedRow.argsOmitted)
    ) {
      return false;
    }
    if (savedRow.result === undefined) return true;
    return (
      liveRow.result !== undefined &&
      sameOrTruncatedToolPayload(savedRow.result, liveRow.result, savedRow.resultOmitted)
    );
  }
  if (savedRow.role === "assistant" || savedRow.role === "thinking") {
    if (savedRow.text === liveRow.text) return true;
    return allowGrowth && liveRow.text.startsWith(savedRow.text);
  }
  return false;
}

function mergeTailRow(savedRow: Message, liveRow: Message): Message {
  if (savedRow.role === "tool") {
    const useLiveArgs = liveRow.args !== undefined && (savedRow.args === undefined || Boolean(savedRow.argsOmitted));
    const useLiveResult = liveRow.result !== undefined;
    return {
      ...savedRow,
      ...liveRow,
      ts: savedRow.ts ?? liveRow.ts,
      path: savedRow.path ?? liveRow.path,
      args: useLiveArgs ? liveRow.args : savedRow.args,
      argsOmitted: useLiveArgs ? liveRow.argsOmitted : savedRow.argsOmitted,
      argsLang: useLiveArgs ? liveRow.argsLang : savedRow.argsLang,
      result: useLiveResult ? liveRow.result : savedRow.result,
      resultOmitted: useLiveResult ? liveRow.resultOmitted : savedRow.resultOmitted,
      resultLang: useLiveResult ? liveRow.resultLang : savedRow.resultLang,
    };
  }
  return {
    ...savedRow,
    ...liveRow,
    ts: savedRow.ts ?? liveRow.ts,
    model: liveRow.model ?? savedRow.model,
  };
}

// Only extend a uniquely anchored final turn. Repeated prompts or mismatched
// preceding context always fall back to the saved snapshot rather than risking
// cross-turn replacement.
function withLiveTail(
  saved: Message[],
  live: Message[],
  options?: ExportMarkdownOptions,
) {
  const isTurnRow = (row: Message) =>
    !IGNORED_ROLES.has(row.role) &&
    !isCompactCommandRow(row) &&
    !isResumeNudgeRow(row) &&
    !(options?.includeTools === false && row.role === "tool") &&
    !(options?.includeThinking === false && row.role === "thinking");
  const liveRows = live.filter(isTurnRow);
  const savedRows = saved.filter(isTurnRow);
  const start = liveRows.findLastIndex((row) => row.role === "user");
  const anchor = savedRows.findLastIndex((row) => row.role === "user");
  if (
    start < 0 ||
    anchor < 0 ||
    !liveRows[start].text.trim() ||
    !sameLiveRow(savedRows[anchor], liveRows[start], false)
  ) {
    return saved;
  }
  const promptText = liveRows[start].text;
  const repeatedInSaved = savedRows.some(
    (row, i) => i < anchor && row.role === "user" && row.text === promptText,
  );
  const repeatedInLive = liveRows.some(
    (row, i) => i < start && row.role === "user" && row.text === promptText,
  );
  if (repeatedInSaved || repeatedInLive) return saved;
  if (start > 0) {
    if (anchor < start) return saved;
    for (let i = 0; i < start; i += 1) {
      const savedBefore = savedRows[anchor - start + i];
      const liveBefore = liveRows[i];
      if (isCompactSummaryRow(savedBefore) || isCompactSummaryRow(liveBefore)) return saved;
      if (!sameLiveRow(savedBefore, liveBefore, false)) return saved;
    }
  }
  const tail = liveRows.slice(start + 1);
  const persisted = savedRows.slice(anchor + 1);
  if (
    !tail.length ||
    persisted.length > tail.length ||
    tail.some(
      (row) =>
        isCompactSummaryRow(row) ||
        (row.role !== "assistant" && row.role !== "thinking" && row.role !== "tool"),
    )
  ) {
    return saved;
  }
  for (const [index, row] of persisted.entries()) {
    const current = tail[index];
    if (!sameLiveRow(row, current, index === persisted.length - 1)) return saved;
  }
  const rawAnchor = saved.lastIndexOf(savedRows[anchor]);
  if (rawAnchor < 0) return saved;
  const mergedTail = tail.map((row, index) =>
    index < persisted.length ? mergeTailRow(persisted[index], row) : row,
  );
  return [...saved.slice(0, rawAnchor + 1), ...mergedTail];
}

export async function resolveSessionMessagesForExport(
  session: SessionMeta,
  options?: ExportMarkdownOptions,
): Promise<Message[]> {
  const store = useChatStore.getState();
  const resolved = resolveExportTarget(session, store);
  if (resolved.status === "invalid") throw new Error(t("chat.exportMarkdown.sourceError"));
  const target = resolved.session;
  const loaded = resolveExportSnapshot(target, store);
  const isStreaming = isExportTargetStreaming(target, store);
  const hasPersistedSource = Boolean(target.remote || target.filePath.trim());
  const missingQuestion = loaded && missingPrompt(loaded.messages);
  const memoryComplete =
    loaded &&
    !loaded.loading &&
    !loaded.historyEvicted &&
    !loaded.recoverEarlyHistory &&
    loaded.nextBefore === null &&
    loaded.messages.length > 0 &&
    !missingQuestion;
  if (memoryComplete && (isStreaming || !hasPersistedSource)) {
    return loaded.messages;
  }
  if (!hasPersistedSource) throw new Error(t("chat.exportMarkdown.waitForReply"));
  const saved = await ipc.loadAllSessionMessages(
    target.engine,
    target.sessionId,
    target.workspacePath,
    target.remote ? target.remotePath : undefined,
    ...(options ? [options] as const : []),
  );
  // Re-read store after awaiting IPC so tail merging uses the freshest live
  // messages and respects any mid-flight eviction, collision, or source loss.
  const latestStore = useChatStore.getState();
  const latestResolved = resolveExportTarget(session, latestStore);
  if (latestResolved.status === "invalid") {
    throw new Error(t("chat.exportMarkdown.sourceError"));
  }
  const latestTarget = latestResolved.session;
  const latestLoaded = resolveExportSnapshot(latestTarget, latestStore);
  const latestStreaming = isExportTargetStreaming(latestTarget, latestStore);
  return (isStreaming || latestStreaming) &&
    latestLoaded &&
    !latestLoaded.loading &&
    !latestLoaded.historyEvicted &&
    !latestLoaded.recoverEarlyHistory &&
    !missingPrompt(latestLoaded.messages) &&
    latestLoaded.messages.length > 0
    ? withLiveTail(saved, latestLoaded.messages, options)
    : saved;
}

/** Save formatted Markdown: native OS save dialog written directly by Rust on
 *  desktop (no workspace allowlist failure), browser download on web. */
export async function saveSessionMarkdownFile(
  markdown: string,
  filename: string,
  dialogTitle: string,
): Promise<SaveMarkdownResult> {
  if (!isWeb) {
    const savedPath = await ipc.saveMarkdownExport(dialogTitle, filename, markdown);
    if (!savedPath) return { status: "cancelled" };
    return { status: "saved", path: savedPath };
  }
  const url = URL.createObjectURL(new Blob([markdown], { type: "text/markdown;charset=utf-8" }));
  const anchor = document.createElement("a");
  try {
    anchor.href = url;
    anchor.download = filename;
    document.body.appendChild(anchor);
    anchor.click();
    return { status: "downloaded", filename };
  } finally {
    anchor.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
}
