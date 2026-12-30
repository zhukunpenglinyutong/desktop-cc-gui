import { visit } from "unist-util-visit";
import { unified } from "unified";
import remarkParse from "remark-parse";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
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
import { exportUserContent, MAX_EXPORT_BYTES } from "./export-quick-markdown";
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

// Match the reader's syntax so math and footnotes are recognized outside
// literal code. The parser is reused across all turns in the transcript.
const exportParser = unified().use(remarkParse).use(remarkGfm).use(remarkMath).freeze();

// A block that would leak into the next turn consumes the probe heading.
export function closeOpenFence(text: string, scope?: number): string {
  if (!/[\x60~<\[]|\$\$/.test(text)) return text;
  // remark consumes a document BOM, but a BOM inside a turn is literal.
  // Supply a disposable one so the offsets still index the original text.
  const source = text.startsWith("\uFEFF") ? "\uFEFF" + text : text;
  const tree = exportParser.parse(source + "\n\n---\n\n## end");
  const last = tree.children.at(-1);
  let closing = "";
  if (last?.type === "code" || last?.type === "math") {
    closing = /^(\x60{3,}|~{3,}|\${2,})/.exec(text.slice(last.position?.start.offset))?.[1] ?? "";
  } else if (last?.type === "html") {
    const tag = /^<(pre|script|style|textarea)\b/i.exec(last.value)?.[1];
    if (tag) closing = "</" + tag + ">";
    else if (last.value.startsWith("<!--")) closing = "-->";
    else if (last.value.startsWith("<?")) closing = "?>";
    else closing = last.value.startsWith("<![CDATA[") ? "]]>" : ">";
  }

  // Links and footnotes have document scope. Rename only parsed references and
  // definitions, preserving visible labels, inline code and literal examples.
  if (scope !== undefined && text.includes("]:")) {
    const edits: { start: number; end: number; value: string }[] = [];
    const ids = new Map<string, string>();
    visit(tree, (node) => {
      if (node.type !== "definition" && node.type !== "linkReference" && node.type !== "imageReference" &&
          node.type !== "footnoteDefinition" && node.type !== "footnoteReference") return;
      const start = node.position?.start.offset;
      const end = node.position?.end.offset;
      if (node.identifier && start !== undefined && end !== undefined && end <= text.length) {
        const id = ids.get(node.identifier) ?? "turn-" + scope + "-" + ids.size;
        ids.set(node.identifier, id);
        if (node.type === "footnoteReference") {
          edits.push({ start: start + 2, end: end - 1, value: id });
        } else if (node.type === "definition" || node.type === "footnoteDefinition") {
          // An escaped closing bracket can be part of the label itself.
          const label = /^\[(?:\\[\s\S]|[^\]\\])+\]:/.exec(text.slice(start, end));
          const prefix = node.type === "footnoteDefinition" ? 2 : 1;
          if (label) edits.push({ start: start + prefix, end: start + label[0].length - 2, value: id });
        } else {
          // The final label may contain an escaped opening bracket.
          const suffix = node.referenceType === "shortcut" ? ""
            : /\[(?:\\[\s\S]|[^\[\]\\])*\]$/.exec(text.slice(start, end))?.[0];
          if (suffix !== undefined) edits.push({ start: end - suffix.length, end, value: "[" + id + "]" });
        }
      }
    });
    let cursor = 0;
    const parts: string[] = [];
    for (const edit of edits.sort((a, b) => a.start - b.start)) {
      parts.push(text.slice(cursor, edit.start), edit.value);
      cursor = edit.end;
    }
    text = parts.join("") + text.slice(cursor);
  }
  return closing ? text + (text.endsWith("\n") ? "" : "\n") + closing : text;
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
  const safeBody = text.replace(/<\/details\s*>/gi, "&lt;/details&gt;");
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
      const stripped = exportUserContent(message, true);
      const imageCount = message.imageCount ?? message.images?.length ?? 0;
      if (!stripped.text.trim() && !imageCount) continue;
      sections.push({
        kind: "user",
        text: closeOpenFence(stripped.text, exportedCount),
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
      const trimmed = closeOpenFence(message.text.replace(/[ \t\r\n]+$/, ""), exportedCount);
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
      const imageCount = message.imageCount ?? message.images?.length ?? 0;
      if (!message.text.trim() && imageCount === 0) continue;
      const trimmed = message.text.replace(/[ \t\r\n]+$/, "");
      const section = ensureAssistantSection(message);
      if (trimmed) section.parts.push({ kind: "text", text: closeOpenFence(trimmed, exportedCount) });
      if (imageCount > 0) section.parts.push({ kind: "text", text: `*${labels.attachedImages(imageCount)}*` });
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

  const markdown = `${renderedSections.join("\n\n---\n\n")}\n`;
  if (new TextEncoder().encode(markdown).length > MAX_EXPORT_BYTES) {
    throw new Error(t("chat.exportMarkdownTooLarge"));
  }
  return { markdown, exportedCount };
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
  if (!omittedByHost) {
    // The web host trims even short string fields to bound wire padding.
    // Only the live side needs that normalization. Keep desktop, structured
    // values and whitespace inside a tool's output exact.
    return sameToolValue(savedValue, liveValue) ||
      (isWeb && typeof liveValue === "string" && savedValue === liveValue.trim());
  }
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
      (savedRow.imageCount ?? savedRow.images?.length ?? 0) === (liveRow.imageCount ?? liveRow.images?.length ?? 0)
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
  signal?: AbortSignal,
): Promise<Message[]> {
  signal?.throwIfAborted();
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
  if (memoryComplete && !hasPersistedSource) {
    return loaded.messages;
  }
  if (!hasPersistedSource) throw new Error(t("chat.exportMarkdown.waitForReply"));
  const saved = await ipc.loadAllSessionMessages(
    target.engine,
    target.sessionId,
    target.workspacePath,
    target.remote ? target.remotePath : undefined,
    options,
    target.remote ? undefined : target.filePath,
    ...(signal ? [signal] : []),
  );
  signal?.throwIfAborted();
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
