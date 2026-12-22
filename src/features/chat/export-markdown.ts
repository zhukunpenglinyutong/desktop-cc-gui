import { engineDisplayName } from "@/components/application/ai-chat/session-engine-filter";
import { AGENT_STATUS_ROLE, ipc, type Message, type SessionMeta } from "@/lib/ipc";
import { isWeb } from "@/lib/platform";
import { sessionTitle } from "@/lib/session-title";
import { stripUserEnvelopes } from "./components/conversation-toc";
import { isCompactCommandRow, isCompactSummaryRow, isResumeNudgeRow } from "./internal-rows";
import { sessionKey, useChatStore } from "./store";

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
  try {
    const raw = window.localStorage.getItem(EXPORT_MARKDOWN_PREFS_KEY);
    if (!raw) return { ...DEFAULT_EXPORT_MARKDOWN_OPTIONS };
    const parsed = JSON.parse(raw) as Partial<ExportMarkdownOptions> | null;
    if (!parsed || typeof parsed !== "object") {
      return { ...DEFAULT_EXPORT_MARKDOWN_OPTIONS };
    }
    return {
      includeThinking: parsed.includeThinking === true,
      includeTools: parsed.includeTools === true,
    };
  } catch {
    return { ...DEFAULT_EXPORT_MARKDOWN_OPTIONS };
  }
}

export function writeExportMarkdownPrefs(options: ExportMarkdownOptions): void {
  try {
    window.localStorage.setItem(
      EXPORT_MARKDOWN_PREFS_KEY,
      JSON.stringify({
        includeThinking: Boolean(options.includeThinking),
        includeTools: Boolean(options.includeTools),
      }),
    );
  } catch {
    // Storage quota or private mode: ignore persistence failures silently.
  }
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
  const parsed = new Date(ts);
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
  if (!bounded || WINDOWS_RESERVED_NAME.test(bounded)) return "";
  return bounded;
}

export function buildExportFilename(
  session: Pick<SessionMeta, "sessionId" | "title" | "customTitle">,
  now = new Date(),
): string {
  const titleBase = sanitizeFilenameBase(sessionTitle(session, ""));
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

function serializeToolPayload(
  value: unknown,
  labels: Pick<ExportMarkdownLabels, "toolOutputTruncated">,
): { text: string; lang: string } | null {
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
  if (!trimmed) return null;
  const chars = Array.from(trimmed);
  if (chars.length <= MAX_TOOL_PAYLOAD_CHARS) {
    return { text: trimmed, lang };
  }
  const omitted = chars.length - MAX_TOOL_PAYLOAD_CHARS;
  return {
    text: `${chars.slice(0, MAX_TOOL_PAYLOAD_CHARS).join("")}\n\n... (${labels.toolOutputTruncated(omitted)})`,
    lang,
  };
}

function renderThinkingDetails(text: string, summaryLabel: string): string {
  const safeSummary = escapeHtmlText(summaryLabel);
  // Neutralize literal closing tags inside reasoning text so they cannot close
  // the outer collapsible block early and spill into subsequent turns.
  const safeBody = text.trim().replace(/<\/details\s*>/gi, "&lt;/details&gt;");
  return `<details>\n<summary>${safeSummary}</summary>\n\n${safeBody}\n\n</details>`;
}

function renderToolDetails(message: Message, labels: ExportMarkdownLabels): string {
  const name = message.text.trim() || "tool";
  const summary = escapeHtmlText(labels.toolSummary(name, message.path));
  const blocks: string[] = [];
  const argsBlock = serializeToolPayload(message.args, labels);
  if (argsBlock) {
    blocks.push(`**${labels.toolArgsLabel}**\n\n${fencedCodeBlock(argsBlock.text, argsBlock.lang)}`);
  }
  const resultBlock = serializeToolPayload(message.result, labels);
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
        text: stripped.text,
        agentName: stripped.agentName,
        imageCount,
        ts: message.ts ?? null,
      });
      exportedCount += 1;
      continue;
    }

    if (message.role === "thinking") {
      if (!options.includeThinking) continue;
      const trimmed = message.text.trim();
      if (!trimmed) continue;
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
      const trimmed = message.text.trim();
      if (!trimmed) continue;
      const section = ensureAssistantSection(message);
      section.parts.push({ kind: "text", text: trimmed });
      exportedCount += 1;
    }
  }

  if (exportedCount === 0) {
    return { markdown: "", exportedCount: 0 };
  }

  const title = sessionTitle(session, labels.untitledSession);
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

/** Resolve the full message list for export.
 *  - Idle persisted sessions always read from the backend's cached parser so
 *    external edits, cross-client turns, or evicted/partial caches cannot
 *    silently truncate or stale the export.
 *  - In-flight streaming or not-yet-persisted sessions reuse in-memory state
 *    only when it is complete (not loading, not evicted, no dropped early
 *    deltas, no unloaded prefix, and not an observed-only mid-session tail). */
export async function resolveSessionMessagesForExport(
  session: SessionMeta,
): Promise<Message[]> {
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const store = useChatStore.getState();
  const loaded = store.bySession[key];
  const isStreaming = Boolean(store.streamingByKey[key] || loaded?.streaming);
  const hasPersistedSource = Boolean(
    session.remote ? session.remotePath?.trim() : session.filePath.trim(),
  );
  const observedOnlyTail = Boolean(
    loaded &&
      loaded.messages.some((m) => m.observedTurn !== undefined) &&
      !loaded.messages.some((m) => m.role === "user"),
  );
  const memoryComplete = Boolean(
    loaded &&
      !loaded.loading &&
      !loaded.historyEvicted &&
      !loaded.recoverEarlyHistory &&
      loaded.nextBefore === null &&
      loaded.messages.length > 0 &&
      !observedOnlyTail,
  );
  if (memoryComplete && (isStreaming || !hasPersistedSource)) {
    return loaded!.messages;
  }
  return ipc.loadAllSessionMessages(
    session.engine,
    session.sessionId,
    session.workspacePath,
    session.remote ? session.remotePath : undefined,
  );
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
