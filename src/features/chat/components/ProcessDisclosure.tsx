import { lazy, memo, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { useReducedMotion } from "motion/react";
import Brain from "lucide-react/dist/esm/icons/brain";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { MessageCopyButton } from "./MessageCopyButton";
import { cx } from "@/utils/cx";
import { StepRow, type TaskListChip } from "@/components/application/task-list/task-list";
import { getFileTreeIconSvg } from "@/features/files/fileIcons";
import { useChatFileOpener, type ChatFileOpener } from "@/features/chat/open-chat-file";
import { markToolKeys, toolEntranceKey, type ProcessItem } from "./timeline-rows";
import { ToolPayloadViewer } from "./ToolPayloadViewer";
import { useLiveReveal } from "./use-live-reveal";
import { useRevealedText } from "./reveal-text";
import type { MemoryCitation } from "../codex-memory-citation";
import { MemoryCitationDisclosure } from "./MemoryCitationDisclosure";

/** Classify a tool-call label (tool name or shell command) into a type chip. */
function toolTypeKey(text: string): string {
  const tokens = text.toLowerCase().split(/[^a-z_]+/).filter(Boolean);
  const tokenSet = new Set(tokens);
  const has = (...names: string[]) => names.some((name) => tokenSet.has(name));
  if (has("web_search", "websearch", "web", "fetch", "browse")) return "toolTypeWeb";
  if (has("bash", "sh", "shell", "zsh", "terminal", "run_command")) return "toolTypeShell";
  if (has("read", "cat", "view", "read_file", "open_file")) return "toolTypeRead";
  if (has("write", "edit", "write_file", "edit_file", "apply_patch", "patch", "sed")) return "toolTypeEdit";
  if (has("grep", "glob", "rg", "find", "ls", "search", "search_files")) return "toolTypeSearch";
  if (has("task", "agent", "spawn")) return "toolTypeTask";
  // Multi-word labels are shell commands surfaced by engines like codex.
  if (tokens.length > 1 || text.includes(" ")) return "toolTypeShell";
  return "toolTypeTool";
}

/** Tools whose path argument always names a file, or always a folder. The
 * rest (grep's path can be either) fall back to the extension heuristic. */
const FILE_TARGET_TOOLS = new Set(["read", "write", "edit", "multiedit", "notebookedit", "read_file", "write_file", "edit_file"]);
const FOLDER_TARGET_TOOLS = new Set(["ls", "glob", "list_directory"]);

function targetIsDir(tool: string, name: string): boolean {
  const key = tool.trim().toLowerCase();
  if (FILE_TARGET_TOOLS.has(key)) return false; // `Makefile`, `Dockerfile`
  if (FOLDER_TARGET_TOOLS.has(key)) return true; // `release/v1.2`
  // Same heuristic as the composer file tags: extension-less = folder.
  return !name.includes(".");
}

/** File chip for a tool call's target path. Glob patterns, URLs, and
 * path-less calls get no chip — a pattern is not a file you can open, and a
 * URL's last segment (search targets like `artifact://0` → "0") would render
 * as a meaningless folder chip. */
function fileChipFor(
  path: string | null | undefined,
  tool: string,
  opener: ChatFileOpener | null | undefined,
  t: TFunction,
): TaskListChip | null {
  if (!path || /[*?{}[\]]/.test(path) || path.includes("://")) return null;
  // Read selectors (`file.ts:301-591:raw`, `img.svg:img`) are read modifiers,
  // not part of the file name — strip trailing `:` segments that are line
  // ranges or selector keywords. (Windows drive `C:` survives: its segment
  // starts with a backslash path, not a digit/keyword.)
  const segments = path.split(":");
  while (segments.length > 1) {
    const last = segments[segments.length - 1];
    if (/^\d/.test(last) || last === "raw" || last === "img" || last === "conflicts") {
      segments.pop();
    } else break;
  }
  const target = segments.join(":");
  const name = target.split(/[\\/]/).pop() ?? "";
  if (!name || name === "." || name === "..") return null;
  const isDir = targetIsDir(tool, name);
  return {
    label: name,
    icon: (
      <span
        aria-hidden
        className="text-foreground-icon-tertiary [&>svg]:size-3.5"
        dangerouslySetInnerHTML={{ __html: getFileTreeIconSvg(name, isDir) }}
      />
    ),
    // Folders have no file to open, and `~/` / `../` targets never resolve;
    // every other target opens in the center editor, which is also where
    // image targets land (ImageFileView + lightbox), so clicking a
    // screenshot's chip previews it.
    ...(opener && !isDir && opener.canOpen(target)
      ? {
          title: target,
          selectLabel: t("chat.toolFileOpen", { name }),
          onSelect: () => opener.open(target),
        }
      : {}),
  };
}

type ProcessSection =
  | { type: "thinking"; text: string; live?: boolean; firstIndex: number }
  | { type: "commentary" | "context_summary"; text: string; live?: boolean; firstIndex: number; citation?: MemoryCitation }
  | {
      type: "tools";
      calls: {
        text: string;
        path: string | null;
        args?: unknown;
        result?: unknown;
        index: number;
      }[];
      firstIndex: number;
    };

const PROCESS_PAGE_SIZE = 40;

export type ProcessSearchTarget = { itemIndex: number; lastItemIndex?: number; requestKey: string };
export type ProcessExpansionChoices = { groups: Map<number, boolean>; tools: Set<number> };

function groupProcessSections(items: ProcessItem[], offset: number): ProcessSection[] {
  const sections: ProcessSection[] = [];
  items.forEach((item, localIndex) => {
    const index = offset + localIndex;
    if (item.type === "thinking") {
      sections.push({ type: "thinking", text: item.text, live: item.live, firstIndex: index });
    } else if (item.type === "commentary" || item.type === "context_summary") {
      sections.push({ type: item.type, text: item.text, live: item.live, firstIndex: index, citation: item.citation });
    } else {
      const last = sections[sections.length - 1];
      const call = {
        text: item.text,
        path: item.path ?? null,
        args: item.args,
        result: item.result,
        index,
      };
      if (last?.type === "tools") last.calls.push(call);
      else sections.push({ type: "tools", calls: [call], firstIndex: index });
    }
  });
  return sections;
}

/** Freeze LogRow's `reduce` on first paint so a later parent render cannot
 * flip it mid-entrance (initial only runs on mount). */
const FrozenStepRow = memo(function FrozenStepRow({
  play,
  text,
  path,
  args,
  result,
  first,
  last,
  index,
  seq,
  choices,
  fileOpener,
}: {
  play: boolean;
  text: string;
  path: string | null;
  args?: unknown;
  result?: unknown;
  first: boolean;
  last: boolean;
  index: number;
  seq?: number;
  choices?: ProcessExpansionChoices;
  /** Opens a tool call's target file; null disables the chip affordance. */
  fileOpener?: ChatFileOpener | null;
}) {
  const reduceRef = useRef(!play);
  const { t } = useTranslation();
  const [open, setOpen] = useState(() => seq !== undefined && choices?.tools.has(seq) === true);
  const hasPayload = args != null || result != null;
  const fileChip = fileChipFor(path, text, fileOpener, t);
  const step = {
    label: text,
    chips: [
      ...(fileChip ? [fileChip] : []),
      { label: t(`chat.${toolTypeKey(text)}`) },
    ],
  };
  return (
    <StepRow
      step={step}
      active={false}
      first={first}
      last={last}
      reduce={reduceRef.current}
      processItemIndex={index}
    >
      {hasPayload ? (
        <div className="-mt-0.5 mb-1">
          <button
            type="button"
            aria-expanded={open}
            aria-label={open ? t("chat.toolCallCollapse") : t("chat.toolCallExpand")}
            onClick={(e) => {
              e.stopPropagation();
              if (seq !== undefined && choices) {
                if (open) choices.tools.delete(seq);
                else choices.tools.add(seq);
              }
              setOpen(!open);
            }}
            className="flex cursor-pointer items-center gap-0.5 text-caption-1-regular text-text-tertiary transition-colors hover:text-text-secondary"
          >
            <ChevronRight
              className={cx("size-3 transition-transform duration-150", open && "rotate-90")}
              aria-hidden
            />
            <span>{t("chat.toolCallArgs")}</span>
          </button>
          {open ? (
            <ToolPayloadViewer
              toolName={text}
              path={path}
              args={args}
              result={result}
            />
          ) : null}
        </div>
      ) : null}
    </StepRow>
  );
});

/** Thinking body: brain header + left-railed gray content, mirroring the
 * reference chat UI. Plain pre-wrapped text — never markdown-reparsed per
 * delta — but paced by the same reveal as assistant markdown: a provider
 * burst (at 200 tok/s OMP writes ~100 characters every ~144ms) is spread
 * across the frames of its own arrival cadence instead of landing whole. */
export function ThinkingSurface({
  text,
  title,
  live,
  itemIndex,
}: {
  text: string;
  title?: string;
  live?: boolean;
  itemIndex?: number;
}) {
  const controller = useLiveReveal(text, Boolean(live));
  const revealed = useRevealedText(controller, 0, text);
  const body = live ? revealed : text;
  return (
    <div className="flex flex-col gap-1">
      {title && (
        <div className="flex items-center gap-1.5 text-body-regular text-text-tertiary">
          <Brain className="size-3.5" aria-hidden />
          <span>{title}</span>
        </div>
      )}
      <div
        data-process-text={itemIndex}
        className="ml-2 whitespace-pre-wrap break-words border-l border-foreground-icon-quaternary pl-4 text-[12px] leading-[1.65] text-text-tertiary"
      >
        {body}
      </div>
    </div>
  );
}

type ExpansionProps = { auto: boolean; live: boolean; thinking: boolean; answered: boolean };


/** Pure transition table for the expanded-state machine: given the previous
 *  and current prop snapshot plus the user's override flag, decide the next
 *  expanded/overridden pair. Automation opens a run while it is the latest
 *  one and keeps it open through thinking pauses/resumes; it folds only once
 *  the run is actually over — assistant text appeared after it, or the turn
 *  settled. Thinking settles at every tool boundary, so folding there made a
 *  still-running process disappear mid-turn. A superseded or turn-settled
 *  row folds too, until the user's own click takes over. */
function expansionTransition(
  prev: ExpansionProps,
  next: ExpansionProps,
  expanded: boolean,
  overridden: boolean,
  thinkingAutoCollapse: boolean,
): { expanded: boolean; overridden: boolean } {
  if (next.auto && !prev.auto) {
    // Became the latest row: open it and hand control back to automation.
    return { expanded: true, overridden: false };
  }
  if (next.thinking && !prev.thinking && !overridden && !next.answered) {
    // Thinking resumed inside a still-running run (extended reasoning
    // between tool calls): show it again, unless answer text after this run
    // already marked the run as finished.
    return { expanded: true, overridden };
  }
  if (thinkingAutoCollapse && !overridden) {
    if (!next.auto && prev.auto) {
      // A newer process run took over: this one is no longer the live tail.
      return { expanded: false, overridden };
    }
    // Fold only when the run is actually over: the assistant started writing
    // text after it, or the turn settled. The thinking-settled edge alone is
    // not a boundary — it fires at every tool call.
    if (next.answered || (prev.live && !next.live)) {
      return { expanded: false, overridden };
    }
  }
  if (!next.auto && !next.live) {
    const superseded = prev.auto;
    const turnJustSettled = prev.live;
    if ((superseded || turnJustSettled) && !overridden) {
      return { expanded: false, overridden };
    }
  }
  return { expanded, overridden };
}


/** Expanded-state hook: holds the expanded flag and the user's override,
 *  delegating every prop-change decision to `expansionTransition`. */
function useProcessExpansion(
  autoExpand: boolean,
  turnLive: boolean,
  hasLiveThinking: boolean,
  answered: boolean,
  thinkingAutoCollapse: boolean,
  searchRequest?: string,
  manual?: boolean,
) {
  // Mount in the state the transitions below would have reached: a row that
  // remounts (virtualized scroll, keep-alive eviction, revealed after its turn
  // settled in the background) must not reopen a run that already folded.
  const [expanded, setExpanded] = useState(
    searchRequest !== undefined
      || (manual ?? (autoExpand && !(thinkingAutoCollapse && (answered || !turnLive)))),
  );
  // Once the user clicks the header, their choice wins over the auto
  // expand/collapse driven by streaming state.
  const [overridden, setOverridden] = useState(searchRequest !== undefined || manual !== undefined);
  // React-blessed adjust-during-render: previous prop values live in state,
  // so a prop change settles in the same commit that observed it — no
  // one-frame paint of the stale expanded value.
  const [prev, setPrev] = useState({ auto: autoExpand, live: turnLive, thinking: hasLiveThinking, answered, searchRequest, manual });
  const next = { auto: autoExpand, live: turnLive, thinking: hasLiveThinking, answered, searchRequest, manual };
  if (
    prev.auto !== next.auto
    || prev.live !== next.live
    || prev.thinking !== next.thinking
    || prev.answered !== next.answered
    || prev.searchRequest !== next.searchRequest
    || prev.manual !== manual
  ) {
    setPrev(next);
    const requested = searchRequest !== undefined && searchRequest !== prev.searchRequest ? true : manual;
    const settled = requested === undefined
      ? expansionTransition(prev, next, expanded, overridden, thinkingAutoCollapse)
      : { expanded: requested, overridden: true };
    // Setting state to its current value bails out without a re-render, so
    // the no-op transitions are free.
    setOverridden(settled.overridden);
    setExpanded(settled.expanded);
  }
  const setManualExpanded = (value: boolean) => {
    setOverridden(true);
    setExpanded(value);
  };
  return { expanded, setManualExpanded };
}

/** Count the first `limit` tool calls the entrance animation has not played for
 *  yet; a bounded scan keeps large processes cheap. */
function countUnseenTools(
  items: ProcessItem[],
  processId: number,
  seenTools: Set<string>,
  limit = 2,
): number {
  let count = 0;
  for (let index = 0; index < items.length && count < limit; index++) {
    if (items[index].type === "tool" && !seenTools.has(toolEntranceKey(processId, index))) {
      count++;
    }
  }
  return count;
}

/** Collapsed summary line: a lone thinking block is titled by the header
 * itself; mixed runs read "思考 N 次 工具调用 M 次". */
function processSummaryLabel(t: TFunction, items: ProcessItem[], singleThinking: boolean): string {
  if (singleThinking) return t("chat.thinkingProcess");
  let thinking = 0;
  let tools = 0;
  let summaries = 0;
  for (const item of items) {
    if (item.type === "thinking") thinking++;
    else if (item.type === "tool") tools++;
    else if (item.type === "context_summary") summaries++;
  }
  const parts: string[] = [];
  if (items.length > thinking + tools) parts.push(t("chat.processDetails"));
  if (thinking && tools) parts.push(t("chat.processSummary", { thinking, tools }));
  else if (thinking) parts.push(t("chat.thinkingCount", { count: thinking }));
  else if (tools) parts.push(t("chat.toolCalls", { count: tools }));
  if (summaries) parts.push(t("chat.compactionCount", { count: summaries }));
  return parts.join(" · ");
}

function useProcessPage(items: ProcessItem[], searchTarget?: ProcessSearchTarget, choices?: ProcessExpansionChoices) {
  // Undefined restores the inspected tool. Null explicitly follows the newest page.
  const [selectedPage, setSelectedPage] = useState<number | null | undefined>(() =>
    searchTarget ? Math.floor(searchTarget.itemIndex / PROCESS_PAGE_SIZE) : undefined,
  );
  const [handledSearch, setHandledSearch] = useState(searchTarget?.requestKey);
  if (handledSearch !== searchTarget?.requestKey) {
    setHandledSearch(searchTarget?.requestKey);
    if (searchTarget) setSelectedPage(Math.floor(searchTarget.itemIndex / PROCESS_PAGE_SIZE));
  }
  const lastPage = Math.max(0, Math.ceil(items.length / PROCESS_PAGE_SIZE) - 1);
  const inspected = choices?.tools.size ? [...choices.tools].reverse().find(seq =>
    items.some(item => item.seq === seq)) : undefined;
  const detail = inspected === undefined ? lastPage :
    Math.floor(items.findIndex(item => item.seq === inspected) / PROCESS_PAGE_SIZE);
  const page = Math.min(selectedPage === undefined ? detail : selectedPage ?? lastPage, lastPage);
  const start = page * PROCESS_PAGE_SIZE;
  const end = Math.min(start + PROCESS_PAGE_SIZE, items.length);
  const sections = useMemo(
    () => groupProcessSections(items.slice(start, end), start),
    [items, start, end],
  );
  return { selectedPage, setSelectedPage, lastPage, page, start, end, sections };
}

function useRevealProcessItem(expanded: boolean, page: number, searchTarget?: ProcessSearchTarget) {
  const bodyRef = useRef<HTMLDivElement>(null);
  const searchItemIndex = searchTarget?.itemIndex ?? null;
  const searchRequestKey = searchTarget?.requestKey;
  useEffect(() => {
    if (!expanded || searchItemIndex === null || Math.floor(searchItemIndex / PROCESS_PAGE_SIZE) !== page) return;
    const frame = requestAnimationFrame(() => {
      const marker = bodyRef.current?.querySelector<HTMLElement>(`[data-process-item-index="${searchItemIndex}"]`);
      const target = marker?.closest("li") ?? marker;
      target?.scrollIntoView?.({ block: "nearest" });
    });
    return () => cancelAnimationFrame(frame);
  }, [expanded, searchItemIndex, searchRequestKey, page]);
  return bodyRef;
}

function ProcessPagination({
  paging, total,
}: {
  paging: ReturnType<typeof useProcessPage>;
  total: number;
}) {
  const { t } = useTranslation();
  const { selectedPage, setSelectedPage, lastPage, page, start, end } = paging;
  const pageButtonClass = "cursor-pointer rounded px-2 py-1 text-caption-1-regular text-text-secondary hover:bg-background-secondary-default disabled:cursor-default disabled:opacity-40";
  return (
    <nav aria-label={t("chat.processHistoryPages")} className="flex flex-wrap items-center gap-1">
      <button type="button" className={pageButtonClass} disabled={page === 0} onClick={() => setSelectedPage(page - 1)}>
        {t("chat.processPreviousPage")}
      </button>
      <span className="text-caption-1-regular text-text-tertiary" aria-live="off">
        {t("chat.processPageRange", { start: start + 1, end, total })}
      </span>
      <button type="button" className={pageButtonClass} disabled={page === lastPage} onClick={() => setSelectedPage(page + 1 === lastPage ? null : page + 1)}>
        {t("chat.processNextPage")}
      </button>
      <button type="button" className={pageButtonClass} disabled={selectedPage === null || (selectedPage === undefined && page === lastPage)} onClick={() => setSelectedPage(null)}>
        {t("chat.processLatestPage")}
      </button>
    </nav>
  );
}

const ProcessMarkdown = lazy(() => import("./Markdown"));

export function ProcessTextSection({ text, title, live, itemIndex, workspacePath, citation }: {
  text: string;
  title?: string;
  live?: boolean;
  itemIndex: number;
  workspacePath: string;
  citation?: MemoryCitation;
}) {
  return (
    <div data-process-item-index={itemIndex} className="ml-2 text-text-tertiary">
      {title && (
        <div className="mb-1 flex items-center gap-1.5 text-body-regular">
          <Brain className="size-3.5" aria-hidden />
          <span>{title}</span>
        </div>
      )}
      <div data-process-text={itemIndex} data-process-markdown>
        <Suspense fallback={<div className="whitespace-pre-wrap break-words">{text}</div>}>
          <ProcessMarkdown text={text} workspacePath={workspacePath} streaming={live} />
        </Suspense>
      </div>
      {citation && <MemoryCitationDisclosure citation={citation} />}
      {text.trim() && <MessageCopyButton text={text} disabled={live} className="mt-1" />}
    </div>
  );
}

/** Expanded body: thinking runs as railed sections, tool sub-runs as tree
 * rows with file/type chips and a one-time blur-in per new tool call. */
function ProcessDisclosureBody({
  items,
  expanded,
  reduceMotion,
  singleThinking,
  processId,
  seenTools,
  choices,
  searchTarget,
  fileOpener,
  workspacePath,
  thinkingDefaultCollapsed,
  thinkingOverrides,
  onThinkingToggle,
}: {
  items: ProcessItem[];
  expanded: boolean;
  reduceMotion: boolean;
  singleThinking: boolean;
  processId: number;
  seenTools: Set<string>;
  choices?: ProcessExpansionChoices;
  searchTarget?: ProcessSearchTarget;
  fileOpener?: ChatFileOpener | null;
  workspacePath: string;
  thinkingDefaultCollapsed: boolean;
  thinkingOverrides: Record<number, boolean>;
  onThinkingToggle: (index: number, expanded: boolean) => void;
}) {
  const { t } = useTranslation();
  const paging = useProcessPage(items, searchTarget, choices);
  const { page, lastPage, sections } = paging;
  const bodyRef = useRevealProcessItem(expanded, page, searchTarget);
  return (
    <div ref={bodyRef} className="mt-2 flex flex-col gap-3">
      {lastPage > 0 && <ProcessPagination paging={paging} total={items.length} />}
      {sections.map((section) =>
        section.type === "thinking" ? (
          <div key={section.firstIndex} data-process-item-index={section.firstIndex}>
            {thinkingDefaultCollapsed && !singleThinking && (
              <button
                type="button"
                aria-expanded={thinkingOverrides[section.firstIndex] ?? false}
                className="flex cursor-pointer items-center gap-1.5 rounded text-body-regular text-text-tertiary hover:text-text-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring"
                onClick={() => onThinkingToggle(section.firstIndex, !(thinkingOverrides[section.firstIndex] ?? false))}
              >
                <Brain className="size-3.5" aria-hidden />
                {t("chat.thinkingProcess")}
                <ChevronRight className={cx("size-3.5 transition-transform duration-200", thinkingOverrides[section.firstIndex] && "rotate-90")} aria-hidden />
              </button>
            )}
            {/* The first tool adds a heading without replacing the selected text node. */}
            {(singleThinking || !thinkingDefaultCollapsed || thinkingOverrides[section.firstIndex]) && (
              <ThinkingSurface
                text={section.text}
                title={singleThinking || thinkingDefaultCollapsed ? undefined : t("chat.thinkingProcess")}
                live={section.live}
                itemIndex={section.firstIndex}
              />
            )}
          </div>
        ) : section.type === "context_summary" && !section.text.trim() && !section.citation ? (
          <div key={section.firstIndex} data-process-item-index={section.firstIndex} className="ml-2 text-body-regular text-text-tertiary">
            {t("chat.compactedContext")}
          </div>
        ) : section.type !== "tools" ? (
          <ProcessTextSection
            key={section.firstIndex}
            title={section.type === "context_summary" ? t("chat.contextSummary") : undefined}
            text={section.text}
            live={section.live}
            itemIndex={section.firstIndex}
            workspacePath={workspacePath}
            citation={section.citation}
          />
        ) : (
          <ul key={section.firstIndex} className="ml-2 flex flex-col">
            {section.calls.map((call, j) => {
              const play =
                expanded &&
                !reduceMotion &&
                !seenTools.has(toolEntranceKey(processId, call.index));
              return (
                <FrozenStepRow
                  key={items[call.index].seq ?? call.index}
                  index={call.index}
                  seq={items[call.index].seq}
                  choices={choices}
                  play={play}
                  text={call.text}
                  path={call.path}
                  args={call.args}
                  result={call.result}
                  first={j === 0}
                  last={j === section.calls.length - 1}
                  fileOpener={fileOpener}
                />
              );
            })}
          </ul>
        ),
      )}
    </div>
  );
}

const PROCESS_COLLAPSE_MS = 300;

function revealThinking(
  previous: Record<number, boolean>,
  items: ProcessItem[],
  target: ProcessSearchTarget,
) {
  let next = previous;
  const end = target.lastItemIndex ?? target.itemIndex;
  for (let i = target.itemIndex; i <= end && i < items.length; i++) {
    if (items[i].type !== "thinking" || previous[i]) continue;
    if (next === previous) next = { ...previous };
    next[i] = true;
  }
  return next;
}

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined"
    && typeof window.matchMedia === "function"
    && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function useSkipProcessAnimation(items: ProcessItem[], processId: number, seenTools: Set<string>) {
  const reduceMotion = useReducedMotion() ?? false;
  const largeProcess = items.length > PROCESS_PAGE_SIZE;
  const unseenToolCount = largeProcess
    ? 0
    : countUnseenTools(items, processId, seenTools);
  const skipProcessAnimation = reduceMotion || largeProcess || unseenToolCount > 1;
  // Mark after paint, not at animation complete: a virtualizer remount
  // mid-entrance must skip the replay. New keys still play on this first
  // paint because the set is read before this effect runs.
  useLayoutEffect(() => {
    markToolKeys(seenTools, processId, items);
  }, [items, processId, seenTools]);
  return skipProcessAnimation;
}

function useThinkingOverrides(items: ProcessItem[], searchTarget?: ProcessSearchTarget) {
  // Keep individual choices at the run level: adding a tool changes a
  // standalone thinking header into a nested disclosure without losing its
  // choice, and a newly appended thinking section still starts folded.
  const [thinkingOverrides, setThinkingOverrides] = useState<Record<number, boolean>>(() =>
    searchTarget ? revealThinking({}, items, searchTarget) : {},
  );
  const [lastSearch, setLastSearch] = useState(searchTarget?.requestKey);
  if (lastSearch !== searchTarget?.requestKey) {
    setLastSearch(searchTarget?.requestKey);
    if (searchTarget) {
      setThinkingOverrides((prev) => revealThinking(prev, items, searchTarget));
    }
  }
  const setThinkingExpanded = (index: number, value: boolean) => {
    setThinkingOverrides((prev) => ({ ...prev, [index]: value }));
  };
  return { thinkingOverrides, setThinkingExpanded };
}

function useProcessBodyMounted(showBody: boolean, skipProcessAnimation: boolean) {
  const [bodyMounted, setBodyMounted] = useState(showBody);
  useLayoutEffect(() => {
    if (showBody) {
      setBodyMounted(true);
      return;
    }
    if (skipProcessAnimation || prefersReducedMotion()) {
      setBodyMounted(false);
      return;
    }
    const timeout = window.setTimeout(() => setBodyMounted(false), PROCESS_COLLAPSE_MS);
    return () => window.clearTimeout(timeout);
  }, [showBody, skipProcessAnimation]);
  return bodyMounted;
}

type ProcessDisclosureProps = {
  items: ProcessItem[];
  autoExpand?: boolean;
  /** True while the turn is still streaming. A run folds when assistant text
   *  starts after it or, with no answer text, when this goes false. */
  turnLive?: boolean;
  /** True once assistant text exists after this process run in the same turn.
   *  That — not a thinking-settled edge at a tool boundary — is when the run
   *  may fold. */
  answered?: boolean;
  /** True (default): fold a process run, including tools only, once answer
   *  text follows it or the turn settles. False (设置 → 通用 → 行为): keep the
   *  run expanded; the user can still fold it by hand. */
  thinkingAutoCollapse?: boolean;
  thinkingDefaultCollapsed?: boolean;
  processId: number;
  seenTools: Set<string>;
  choices?: ProcessExpansionChoices;
  searchTarget?: ProcessSearchTarget;
  /** Session workspace root, anchoring relative tool paths for the
   *  click-to-open chips. Empty keeps the chips inert. */
  workspacePath?: string;
};

/** A run of middle steps (thinking + tool calls) between chat bubbles: one
 * collapsed summary line ("思考 N 次 工具调用 M 次 >").
 * Expanding shows every step in order — thinking as railed sections, tool
 * sub-runs as tree rows. Height clips via grid-rows (no scaleY/opacity — those
 * leave a compositor ghost over the next bubble). Historical bodies unmount
 * after the close animation so the virtualizer does not keep every SVG tree. */

export const ProcessDisclosure = memo(function ProcessDisclosure({
  items,
  autoExpand = false,
  turnLive = false,
  answered = false,
  thinkingAutoCollapse = true,
  thinkingDefaultCollapsed = false,
  processId,
  seenTools,
  choices,
  searchTarget,
  workspacePath = "",
}: ProcessDisclosureProps) {
  const { t } = useTranslation();
  const fileOpener = useChatFileOpener(workspacePath);
  const hasLiveThinking = items.some((item) => item.type === "thinking" && item.live);
  let manual = choices?.groups.get(processId);
  let hasOpenDetail = false;
  if (choices && (choices.groups.size || choices.tools.size)) {
    for (const item of items) {
      if (item.seq === undefined) continue;
      const choice = choices.groups.get(item.seq);
      if (choice === true) {
        manual = true;
        break;
      }
      if (choice !== false && choices.tools.has(item.seq)) hasOpenDetail = true;
      manual ??= choice;
    }
  }
  const { expanded: groupExpanded, setManualExpanded } = useProcessExpansion(
    autoExpand,
    turnLive,
    hasLiveThinking,
    answered,
    thinkingAutoCollapse,
    searchTarget?.requestKey,
    manual,
  );
  const skipProcessAnimation = useSkipProcessAnimation(items, processId, seenTools);
  // A lone thinking block skips the "思考 1 次" summary: the header is the
  // "思考过程" title itself, and the expanded body drops the inner repeat.
  const singleThinking = items.length === 1 && items[0].type === "thinking";
  const { thinkingOverrides, setThinkingExpanded } = useThinkingOverrides(items, searchTarget);
  // Opening a lone thought (including in history) must not pin the future
  // group open. When tools arrive only the group's own override applies.
  const expanded = singleThinking
    ? thinkingOverrides[0] ?? (!thinkingDefaultCollapsed && groupExpanded)
    : groupExpanded || hasOpenDetail;
  const setManualExpansion = (open: boolean) => {
    if (singleThinking) setThinkingExpanded(0, open);
    if (!singleThinking || !thinkingDefaultCollapsed) setManualExpanded(open);
  };
  function toggleGroup() {
    if (choices && !(singleThinking && thinkingDefaultCollapsed)) {
      for (const { seq } of items) {
        if (seq === undefined) continue;
        // A header click also controls the visibility of its expanded details after a merge.
        if (choices.tools.has(seq)) choices.groups.set(seq, !expanded);
        else choices.groups.delete(seq);
      }
      choices.groups.set(processId, !expanded);
    }
    setManualExpansion(!expanded);
  }
  const label = processSummaryLabel(t, items, singleThinking);
  // A folded row does not keep live thinking mounted (or revealing) behind
  // the clipped grid: expanding is the user's explicit request, and a fresh
  // mount publishes everything already received.
  const bodyMounted = useProcessBodyMounted(expanded, skipProcessAnimation);
  return (
    <div className="mb-1.5 flex flex-col" data-process-row="">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={toggleGroup}
        className="flex w-full cursor-pointer flex-col text-left"
      >
        <span className="flex max-w-full items-center gap-1 py-0.5 text-body-regular text-text-secondary transition-colors hover:text-text-primary">
          {singleThinking && <Brain className="size-3.5" aria-hidden />}
          <span className="min-w-0 break-words">{label}</span>
          <ChevronRight
            className={cx("size-3.5 shrink-0 transition-transform duration-200", expanded && "rotate-90")}
            aria-hidden
          />
        </span>
      </button>
      {/* Height-only clip, not AnimatePresence / scaleY: a presence context
          with initial={false} silently cancels each StepRow's blur-in, and
          scaleY+opacity leaves a compositor ghost over the next bubble. */}
      <div
        aria-hidden={!expanded}
        className={cx(
          "grid",
          !skipProcessAnimation && "transition-[grid-template-rows] duration-300 ease-out motion-reduce:transition-none",
          expanded ? "grid-rows-[1fr]" : "grid-rows-[0fr]",
        )}
      >
        <div className="min-h-0 overflow-hidden">
          {bodyMounted ? (
            <ProcessDisclosureBody
              key={processId}
              items={items}
              expanded={expanded}
              reduceMotion={skipProcessAnimation}
              singleThinking={singleThinking}
              processId={processId}
              seenTools={seenTools}
              choices={choices}
              searchTarget={searchTarget}
              fileOpener={fileOpener}
              workspacePath={workspacePath}
              thinkingDefaultCollapsed={thinkingDefaultCollapsed}
              thinkingOverrides={thinkingOverrides}
              onThinkingToggle={setThinkingExpanded}
            />
          ) : null}
        </div>
      </div>
    </div>
  );
});
