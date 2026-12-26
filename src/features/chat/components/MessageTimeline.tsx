import { parseTextReferenceLocation } from "@/features/files/text-reference";
import { joinPath, useFilesStore } from "@/features/files/store";
import { Fragment, lazy, memo, Suspense, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type MutableRefObject, type RefObject } from "react";
import { useVirtualizer, type Virtualizer } from "@tanstack/react-virtual";
import { useTranslation } from "react-i18next";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import GitFork from "lucide-react/dist/esm/icons/git-fork";
import type { Message } from "@/lib/ipc";

import type { SessionState } from "../store";
import { useChatStore } from "../store";
import { turnStartIndex } from "../internal-rows";
import { timelineColumnClass } from "../chat-column";
import { parseUsage } from "../usage";
import { formatTokens } from "@/utils/format-tokens";
import { cx } from "@/utils/cx";
import { AgentThinking } from "@/components/application/agent-thinking/agent-thinking";
import { useCopied } from "@/hooks/use-copied";
import { sha256Hex } from "@/lib/sha256";
import { useScopedSession } from "../split/session-scope";
import { sessionKey } from "../store/persistence";
import { RunActivityTrigger } from "./run-activity-panel";
import { MessageImages } from "./MessageImages";
import { GrantCard } from "./GrantCard";
import { QuestionRecord } from "./QuestionCard";
import { PlanReviewCard } from "./PlanReviewCard";
import { MESSAGE_ANCHOR_RAIL_BAND_CLASS, MessageAnchorRail } from "./MessageAnchorRail";
import { ConversationToc } from "./ConversationToc";
import { createAnchorRowsBuilder } from "./timeline-anchors";
import { answeredRunSeqs, createTimelineRowsBuilder, collectToolKeys, rowKey, type TimelineRow } from "./timeline-rows";
import { forkUnavailableReason, type ForkUnavailable } from "../fork";
import { formatDuration } from "./format-duration";
import { turnPerformance } from "./turn-performance";
import { modelDisplayName } from "@/features/chat/model-display-name";
import { ProcessDisclosure, type ProcessSearchTarget } from "./ProcessDisclosure";
import { ResponseCheckBadge } from "./response-check-badge";
import { CollapsibleMessage } from "./CollapsibleMessage";
import { SendFollowContext, type PrepareFollow } from "./send-follow";
import { useScrollFollow, useTailPin } from "./use-scroll-follow";
import { ScrollControl } from "./ScrollControl";
import { pluginIdFromRegistryKey, timelineRowRegistry, useRegistry } from "@ccgui/plugin-sdk";
import { PluginBoundary } from "@/features/plugins/boundary/PluginBoundary";
import { useAnchorRailScroll } from "./use-anchor-rail-scroll";
import { useLoadEarlier } from "./use-load-earlier";
import { stripAgentBlock } from "./agent-block";
import { BotAvatarView } from "@/features/bots/bot-avatar";
import { avatarFromLegacyIcon } from "@/features/bots/bot-avatar-model";
import { useBotStore } from "@/features/bots/bot-store";
import { registerShortcutHandler } from "@/features/shortcuts/runtime";
import { TimelineVisibleContext, useTimelineVisible } from "./timeline-visibility";
import { FindOnlyPanel } from "@/components/base/find-panel/find-only-panel";
import {
  clearSearchHighlights,
  findTimelineMatches,
  paintSearchHighlights,
  processMatchRange,
  scrollMatchIntoView,
  searchHighlightSupported,
} from "./timeline-search";

/** 一条消息的分叉锚点：该轮用户消息的原始文本、seq，以及**从尾部数**的同文本序号。 */
export type ForkAnchorTarget = { text: string; seq: number; tail: number };

/**
 * 一次性算出**每条消息**的锚点（用户行取自己，之后的行取最近的前一条用户行）。
 *
 * 分叉按转录本里的用户原文定位。助手回答可能被工具或思考切成多段，气泡也可能
 * 隐去用户的智能体指令，所以直接使用用户行的 message.text。只有图片的提问保留
 * 空文本锚点，供 UI 置灰。若历史从半轮开始，第一条用户行之前的消息没有锚点。
 *
 * ⚠️ **锚点对象必须跨 render 复用**：`forkAnchor` 是行组件（`memo` 默认浅比较）的
 * prop，如果每次算 map 都新建 `{text, seq}` 字面量，那么引用每轮都变——行级 `memo`
 * 就白做了（和当初直接把 `session.messages` 传下去是同一个后果）。所以按消息引用
 * 缓存一份，内容没变就返回同一个对象。`timeline-rows.ts` 的行缓存也依赖同一前提。
 *
 * **`tail` 是消歧的关键**：连发多条相同文本（「继续」×3）时，后端不能只靠 seq 判断
 * 用户点的是哪一条——前端的 seq 是本地累加的（卡片行也占号），与后端重新编号的 seq
 * 不同源，漂移一两格就会把「中间那条」判成最后一条（真机复现过）。`tail` 只数
 * "这条之后还有几条同样文本"，与编号无关；而前端窗口**总是转录本的尾部**（历史是
 * 往前插页），所以两边数出来一致——前提是界面已反映磁盘上的最新内容（限制见后端
 * `ForkAnchor::tail_occurrence` 的注释）。
 *
 * 复杂度：O(n)（倒序数 tail 一趟 + 正序分发一趟）。
 */

/** 按消息引用缓存锚点对象：`text` / `seq` / `tail` 不变就复用同一个引用。 */
const forkAnchorCache = new WeakMap<Message, ForkAnchorTarget>();

function anchorOfUserRow(row: Message, tail: number): ForkAnchorTarget {
  const cached = forkAnchorCache.get(row);
  if (cached && cached.text === row.text && cached.seq === row.seq && cached.tail === tail) {
    return cached;
  }
  const next: ForkAnchorTarget = { text: row.text, seq: row.seq, tail };
  forkAnchorCache.set(row, next);
  return next;
}

export function resolveForkAnchors(
  neighbors: readonly Message[],
): ReadonlyMap<Message, ForkAnchorTarget> {
  // 先倒序数「这条之后还有几条同文本」：从尾部开始，同文本的计数只增不清。
  const tailOf = new Map<Message, number>();
  const seen = new Map<string, number>();
  for (let i = neighbors.length - 1; i >= 0; i -= 1) {
    const row = neighbors[i];
    if (row.role !== "user") continue;
    const tail = seen.get(row.text) ?? 0;
    tailOf.set(row, tail);
    seen.set(row.text, tail + 1);
  }
  const anchors = new Map<Message, ForkAnchorTarget>();
  let current: ForkAnchorTarget | null = null;
  let previousOutput: Message | undefined;
  for (const row of neighbors) {
    // 卡片行（授权 / 问答 / 计划）不是对话轮次：`continue` 而不是清空 `current`，
    // 它们夹在轮次中间，不该切断已有锚点。
    if (row.role === "user") {
      current = anchorOfUserRow(row, tailOf.get(row) ?? 0);
      previousOutput = undefined;
    } else if (row.role === "assistant" || row.role === "tool" || row.role === "thinking") {
      // An observed follow-up without its prompt cannot fork at the older question.
      if (previousOutput && row.observedTurn !== previousOutput.observedTurn) current = null;
      previousOutput = row;
    }
    if (current) anchors.set(row, current);
  }
  return anchors;
}

/** 取某一行的锚点；非消息行（过程组 / 压缩痕迹）没有锚点。 */
function forkAnchorFor(
  row: TimelineRow,
  anchors: ReadonlyMap<Message, ForkAnchorTarget>,
): ForkAnchorTarget | null {
  return row.kind === "msg" ? (anchors.get(row.message) ?? null) : null;
}

const TimelineRowView = memo(function TimelineRowView({
  row,
  activeCompactCommand,
  workspacePath,
  turnLive,
  turnStartSeq,
  autoExpand,
  answered,
  thinkingAutoCollapse,
  thinkingDefaultCollapsed,
  alwaysShowReplyDetails,
  seenTools,
  searchTarget,
  forkAnchor,
  sessionRemote,
  forkPending,
}: {
  row: TimelineRow;
  activeCompactCommand: boolean;
  workspacePath: string;
  /** True while the current turn is still streaming; suppresses the footer. */
  turnLive: boolean;
  /** 当前轮首行的 seq，尚未收到本轮输出时为 null。 */
  turnStartSeq: number | null;
  /** True on the timeline's last process row: it opens on arrival and rides
   * the live tail; a thinking run may still fold once answer text follows it
   * or the turn ends. */
  autoExpand: boolean;
  /** True when assistant text exists after this process run in the same turn:
   *  the point the run may fold instead of disappearing mid-process. */
  answered: boolean;
  /** False keeps a settled thinking row expanded (设置 → 通用 → 行为). */
  thinkingAutoCollapse: boolean;
  thinkingDefaultCollapsed: boolean;
  /** True keeps completed replies' metadata visible without hover (设置 → 通用 → 行为). */
  alwaysShowReplyDetails: boolean;
  seenTools: Set<string>;
  searchTarget?: ProcessSearchTarget;
  /** 这一行自己的分叉锚点（`resolveForkAnchors` 预先算好）。**不要**改回传整份
   *  消息列表：它在每次流式 flush 时都是新数组，行级 `memo` 会全部失效。 */
  forkAnchor: ForkAnchorTarget | null;
  /** 远程会话（不分叉）与该来源会话的分叉在飞标记，透传给消息行。 */
  sessionRemote: boolean;
  forkPending: boolean;
}) {
  // Plugin-defined row kinds (plan §4.2 #5) dispatch to the registered
  // renderer before the builtin switch below; builtin kinds never hit this
  // unless a plugin deliberately shadows one.
  const customRenderers = useRegistry(timelineRowRegistry);
  const custom = customRenderers.find((r) => r.kind === row.kind);
  if (custom) {
    const pluginId = pluginIdFromRegistryKey(custom.id);
    const Renderer = custom.component;
    return (
      <PluginBoundary pluginId={pluginId}>
        <Renderer row={row} />
      </PluginBoundary>
    );
  }
  if (row.kind === "curtain") {
    return <CompactionCurtain state={row.done ? "done" : activeCompactCommand ? "active" : "requested"} />;
  }
  // Every process run — thinking, tools, or both — folds into the same
  // collapsed summary line ("思考 N 次 工具调用 M 次 >"); expanding shows
  // the per-step details.
  if (row.kind === "process") {
    return (
      <ProcessDisclosure
        items={row.items}
        autoExpand={autoExpand}
        turnLive={turnLive}
        answered={answered}
        thinkingAutoCollapse={thinkingAutoCollapse}
        thinkingDefaultCollapsed={thinkingDefaultCollapsed}
        processId={row.firstSeq}
        seenTools={seenTools}
        searchTarget={searchTarget}
        workspacePath={workspacePath}
      />
    );
  }
  return (
    <MessageRow
      message={row.message}
      workspacePath={workspacePath}
      turnFinal={row.turnFinal}
      turnLive={turnLive}
      turnStartSeq={turnStartSeq}
      alwaysShowMeta={alwaysShowReplyDetails}
      sessionRemote={sessionRemote}
      forkPending={forkPending}
      // 一轮里的每个助手分段都解析到**同一个**锚点（`resolveForkAnchors` 按用户
      // 消息分发），把入口摊到每一段只是把同一个操作重复 N 次——真机反馈：一句话
      // 被工具调用拆成几段，每个分段下方都挂一颗分叉图标，长对话看着像刷屏。
      // 只在 `row.turnFinal`（该轮最后一个助手分段）上给入口；流式期间当前轮的
      // 入口保留为禁用占位，元信息则在 `MessageRow` 内按 `!messageLive` 抑制，
      // 避免新一轮开始生成时把历史已完成回复的元信息一并隐藏。
      forkAnchor={row.turnFinal ? forkAnchor : null}
    />
  );
});

/** The one trace host automatic compaction leaves in the transcript: a grey,
 *  right-aligned line where the /compact bubble used to be. It belongs to the
 *  row, so it survives the compaction ending; the engine's own mid-turn
 *  compaction has no row and mounts this component as the tail instead.
 *  An old command alone proves only that compaction was requested. */
export function CompactionCurtain({ state = "active" }: { state?: "active" | "done" | "requested" } = {}) {
  const { t } = useTranslation();
  const label = state === "done" ? t("chat.compactedContext")
    : state === "requested" ? t("chat.compactionRequested") : t("chat.compactingContext");
  return (
    <div className="flex justify-end py-2 pr-1" data-testid="compaction-curtain">
      <span className="text-caption-1-medium text-text-tertiary">
        {`< ${label} >`}
      </span>
    </div>
  );
}

const LazyMarkdown = lazy(() => import("./Markdown"));

/** Markdown body; the react-markdown/highlight stack loads in a lazy chunk. */
function Markdown({ text, workspacePath, streaming }: {
  text: string;
  workspacePath: string;
  streaming?: boolean;
}) {
  return (
    <Suspense
      fallback={
        <div className="prose-chat text-body-regular whitespace-pre-wrap text-text-primary">
          {text}
        </div>
      }
    >
      <LazyMarkdown text={text} workspacePath={workspacePath} streaming={streaming} />
    </Suspense>
  );
}

/** Format a message timestamp: HH:mm today, MM-dd HH:mm this year, full date
 * beyond. ts is RFC3339 (claude/pi) or epoch millis as a string (kimi/dsh). */
function formatMessageTime(ts: string | null | undefined): string | null {
  if (!ts) return null;
  const ms = /^\d+$/.test(ts) ? Number(ts) : Date.parse(ts);
  if (!Number.isFinite(ms)) return null;
  const d = new Date(ms);
  if (!Number.isFinite(d.getTime())) return null;
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  if (d.toDateString() === now.toDateString()) return hm;
  if (d.getFullYear() === now.getFullYear())
    return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hm}`;
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hm}`;
}

/** Compact token usage for one message: "↑3.2k ↓412". Input is the whole
 *  prompt side — fresh tokens plus cache reads/writes — so a cache-heavy turn
 *  does not read as if it had sent almost nothing. */
function formatUsage(usage: unknown): string | null {
  const u = parseUsage(usage);
  if (!u) return null;
  const input = u.input + u.cacheRead + u.cacheWrite;
  if (!input && !u.output) return null;
  const parts: string[] = [];
  if (input) parts.push(`↑${formatTokens(input)}`);
  if (u.output) parts.push(`↓${formatTokens(u.output)}`);
  return parts.join(" ");
}

/** Passive per-message facts under a settled reply: time · duration · token usage · model · effort.
 *  Revealed on hover by default, or kept always visible when `alwaysVisible` is on. */
function MessageMeta({ message, alwaysVisible = false }: { message: Message; alwaysVisible?: boolean }) {
  const { t } = useTranslation();
  const performance = message.role === "assistant"
    ? turnPerformance(
        message.usage,
        message.generationMs,
        message.cacheReadReported,
        message.generationOutputTokens,
      )
    : null;
  const effortText = useMemo(() => {
    if (!message.effort) return null;
    const key = `chat.effort${message.effort.charAt(0).toUpperCase() + message.effort.slice(1).toLowerCase()}`;
    const translated = t(key);
    const effortVal = translated && translated !== key ? translated : message.effort;
    return t("chat.metaEffort", { effort: effortVal });
  }, [message.effort, t]);

  const durationFormatted = useMemo(() => {
    const d = formatDuration(message.durationMs);
    return d ? t("chat.metaDuration", { duration: d }) : null;
  }, [message.durationMs, t]);

  const modelFormatted = useMemo(() => {
    return message.model
      ? t("chat.metaModel", { model: modelDisplayName(message.model) })
      : null;
  }, [message.model, t]);

  const parts = [
    formatMessageTime(message.ts),
    durationFormatted,
    formatUsage(message.usage),
    modelFormatted,
    effortText,
  ].filter((p): p is string => Boolean(p));
  const check = message.responseCheck ?? null;
  const hasPerformance = performance && (
    performance.tokensPerSecond !== null || performance.cacheHitPercent !== null
  );
  if (parts.length === 0 && !check && !hasPerformance) return null;
  return (
    <span className={cx(
      "inline-flex min-w-0 max-w-full flex-wrap items-center gap-1.5 [overflow-wrap:anywhere]",
      !alwaysVisible && "opacity-0 transition-opacity duration-150 group-hover:opacity-100",
    )}>
      {hasPerformance && performance.tokensPerSecond !== null && (
        <span className="rounded-md border border-separator-border bg-background-secondary-default px-1.5 py-0.5 text-caption-2-medium tabular-nums text-text-secondary"
          title={t("chat.metaGenerationSpeedTooltip")}>
          {t("chat.metaGenerationSpeed", {
            speed: new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 }).format(performance.tokensPerSecond),
          })}
        </span>
      )}
      {hasPerformance && performance.cacheHitPercent !== null && performance.cacheReadTokens !== null && (
        <span className="rounded-md border border-separator-border bg-background-secondary-default px-1.5 py-0.5 text-caption-2-medium tabular-nums text-text-secondary"
          title={t("chat.metaCacheHitTooltip", { tokens: formatTokens(performance.cacheReadTokens) })}>
          {t("chat.metaCacheHit", {
            percent: Math.round(performance.cacheHitPercent),
            tokens: formatTokens(performance.cacheReadTokens),
          })}
        </span>
      )}
      {(parts.length > 0 || check) && (
        <span className="text-caption-1-regular tabular-nums text-text-tertiary">
          {parts.join(" · ")}
          {/* Recorded at settle: the response check outlives the tail indicator. */}
          {check && (
            <span className="ml-1.5 inline-flex items-center align-middle">
              <ResponseCheckBadge check={check} />
            </span>
          )}
        </span>
      )}
    </span>
  );
}

/** 消息操作按钮的共用外观。复制常驻；分叉只在该轮最后一个分段、悬停或获焦时
 *  显形（design §4.3.1）。元信息默认走 hover，可在设置中切为常驻。`focus-visible` 是可达性要求（ui-ux-spec §3：按钮类
 *  控件的焦点环只走 focus-visible）——分叉靠 hover 显形，`focus-visible` 让它
 *  在键盘 Tab 到时同样可见，不能只有悬停一条路。
 *  `aria-disabled` 的视觉与 `disabled` 同款：解释性禁用走前者（原生 disabled
 *  收不到 hover / focus，挂在它上面的原因读不到）。 */
const ICON_BTN =
  "message-action-btn flex size-6 cursor-pointer items-center justify-center rounded-md text-foreground-icon-secondary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring focus-visible:outline-none aria-disabled:cursor-not-allowed aria-disabled:opacity-50 aria-disabled:hover:bg-transparent aria-disabled:hover:text-foreground-icon-secondary";

/** 两种禁用分开表达（ui-ux-spec §3「两种禁用分开」）：等待态说"正在做"，
 *  光标是 `wait`；其余（流式期间"还轮不到你"）用 `not-allowed` + 更低的强调。
 *  分两个常量而不是叠加 class，是因为同族的 cursor 工具类会互相覆盖。 */
const ICON_BTN_BUSY = "disabled:cursor-wait disabled:opacity-70";
const ICON_BTN_FROZEN =
  "disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:bg-transparent disabled:hover:text-foreground-icon-secondary";

/** 复制按钮（两侧共用）。
 *
 *  `disabled` 只用于**流式期间**：回复还在增长时点复制只能拿到半句话，而复制成功
 *  会立刻把按钮切成「已复制」——用户以为复制到了完整内容（ui-ux-spec §3「流式期间
 *  保留占位 + 禁用」）。这类原因自明，用原生 `disabled` 即可，不加 tooltip。 */
function CopyButton({
  text,
  className = "",
  disabled = false,
}: {
  text: string;
  className?: string;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  return (
    <button
      type="button"
      // ui-ux-spec §4.2：复制没有别的成功信号，可访问名一起改成「已复制」。
      aria-label={copied ? t("chat.copied") : t("chat.copy")}
      title={copied ? t("chat.copied") : t("chat.copy")}
      disabled={disabled}
      onClick={() => copy(text)}
      className={`${ICON_BTN} ${ICON_BTN_FROZEN} message-copy-btn ${className}`}
    >
      {copied ? (
        <Check className="size-3.5 text-lime-500" aria-hidden />
      ) : (
        <Copy className="size-3.5" aria-hidden />
      )}
    </button>
  );
}

/** 创建分支按钮（**只出现在助手回复下方**；用户气泡没有入口，见 `UserCopyActions`）。可见性由调用方给（「这条消息能否当分叉锚点」），
 *  不可用时**保留占位**：流式期间禁用而非隐藏，看得见但明确不可用比凭空消失
 *  更诚实，也避免回复结束时多出一行的布局跳动（ui-ux-spec §3）。
 *
 *  禁用分两种，不能混（ui-ux-spec §3「两种禁用分开」）：
 *  - **前提不满足**（远程会话 / 引擎不支持）：原因不写在按钮形状上，用户猜不
 *    出来，所以给 `title` 说明缺什么；原生 `disabled` 收不到 hover / focus，
 *    解释文案等于没写，故这类走 `aria-disabled` + 点击守卫。
 *  - **进行中**（这次分叉还在飞，防双击重复分叉）：`disabled:cursor-wait`——
 *    等待态不能用来表达"你还没准备好前提"。
 *  流式期间属于前者之外的第三种：原因自明，原生 `disabled` 即可。 */
function ForkButton({
  unavailable,
  onFork,
  className = "",
}: {
  unavailable: ForkUnavailable | null;
  onFork: () => void;
  className?: string;
}) {
  const { t } = useTranslation();
  const blockedReason =
    unavailable === "remote"
      ? t("chat.forkUnavailableRemote")
      : unavailable === "engine"
        ? t("chat.forkUnavailableEngine")
        : unavailable === "image-only"
          ? t("chat.forkUnavailableImageOnly")
          : null;
  return (
    <button
      type="button"
      // 图标刻意不用 GitBranch：状态栏的 git 分支切换器已经占用那个形状，
      // 两者在同一个应用里不该长得一样（design §4.3.1）。
      aria-label={t("chat.forkConversation")}
      title={blockedReason ?? t("chat.forkConversation")}
      aria-disabled={blockedReason ? true : undefined}
      disabled={unavailable !== null && !blockedReason}
      onClick={() => {
        if (unavailable !== null) return;
        onFork();
      }}
      className={cx(
        ICON_BTN,
        "message-fork-btn",
        unavailable === "busy" ? ICON_BTN_BUSY : ICON_BTN_FROZEN,
        className,
      )}
    >
      <GitFork className="size-3.5" aria-hidden />
    </button>
  );
}

/** Assistant message actions: 复制常驻（高频、成功反馈靠图标），分叉只在
 *  悬停 / 聚焦时显形（低频、图标本身没有成功反馈，常驻只会给长对话加噪声）。 */
function MessageActions({
  text,
  live,
  showFork,
  forkUnavailable,
  onFork,
}: {
  text: string;
  /** 本轮还在流式：复制与分叉**一起**禁用（规范要求两个按钮同源），避免复制到半句话。 */
  live: boolean;
  /** 这一行是回合末尾且能回溯到该轮用户消息；不能时只撤掉分支按钮，复制仍在。 */
  showFork: boolean;
  forkUnavailable: ForkUnavailable | null;
  onFork: () => void;
}) {
  return (
    <div className="flex items-center gap-0.5">
      <CopyButton text={text} disabled={live} />
      {showFork && (
        <ForkButton
          unavailable={forkUnavailable}
          onFork={onFork}
          // 分叉不常驻：悬停这条回复（或键盘 Tab 到它）才显形，与用户气泡的
          // 复制入口同一形态。视觉噪声归零，占位尺寸不变，显隐不引起布局跳动。
          className="opacity-0 transition-opacity duration-150 group-hover:opacity-100 focus-visible:opacity-100 motion-reduce:transition-none"
        />
      )}
    </div>
  );
}

/** 用户气泡的复制入口：**hover / 聚焦时出现**，不常驻。
 *
 *  用户气泡上刻意**没有**分叉入口：实际使用中创建分支几乎都是基于助手回复发起的
 *  （「这一轮答得不错，从这儿分个支」），用户气泡常驻一组图标只会让长对话更密。
 *  分叉入口只出现在助手消息下方，且只在该轮最后一个分段、悬停 / 聚焦时显形
 *  （可 Tab 聚焦），见 `MessageActions` 与 `TimelineRowView`。
 *
 *  复制保留：它是气泡上唯一有用的动作，沿用改动前的 hover 形态
 *  （`opacity-0 group-hover:opacity-100 focus-visible:opacity-100`）——
 *  `focus-visible` 一并点亮，键盘用户 Tab 到时才看得见。 */
function UserCopyActions({ text }: { text: string }) {
  if (!text.trim()) return null;
  return (
    <div className="mt-0.5 flex items-center gap-0.5">
      <CopyButton
        text={text}
        className="opacity-0 transition-opacity duration-150 group-hover:opacity-100 focus-visible:opacity-100"
      />
    </div>
  );
}

/** The badge above a user bubble: which bot authored the prompt.
 *
 *  The committed message only carries the name, icon and bot id, so the avatar
 *  resolves against the live bot list first (an edited bot shows its new look
 *  on old turns too). When the bot is gone or built-in, the recorded icon is
 *  the fallback — an emoji as-is, an id-shaped stand-in otherwise — so the
 *  slot is never empty. Rendering goes through the same `BotAvatarView` every
 *  other surface uses, so the badge avatar moves like the settings list. */
function AgentBadge({
  name,
  icon,
  botId,
}: {
  name: string;
  icon?: string;
  botId?: string;
}) {
  const { t } = useTranslation();
  const visible = useTimelineVisible();
  const bot = useBotStore((s) =>
    botId ? s.bots.find((entry) => entry.id === botId) : undefined,
  );
  const avatar = bot?.avatar ?? avatarFromLegacyIcon(icon, botId || icon || name);
  return (
    <span
      aria-label={t("chat.agentBadge", { name })}
      className="mb-1 flex items-center gap-1 text-caption-1-regular text-text-tertiary"
    >
      <span aria-hidden className="flex">
        <BotAvatarView avatar={avatar} seed={botId || name} size={14} paused={!visible} />
      </span>
      {name}
    </span>
  );
}

/** User bubble. The agent block sendPrompt appended stays in history (the
 *  CLI transcript owns it), but the bubble strips it and carries the agent
 *  identity as a small badge above, mirroring the meta row's caption type. */
function UserMessageRow({ message, workspacePath }: { message: Message; workspacePath: string }) {
  const stripped = useMemo(() => stripAgentBlock(message.text), [message.text]);
  const renderedText = useMemo(() => {
    const root = workspacePath;
    if (!root || !stripped.text.includes("#L")) return stripped.text;
    const lines = stripped.text.split("\n");
    return lines.map((line, index) => {
      const location = lines[index + 1]?.startsWith("> ") ? parseTextReferenceLocation(line) : null;
      return (
        <Fragment key={index}>
          {location ? (
            <button
              type="button"
              className="max-w-full text-left underline underline-offset-2"
              onClick={() => void useFilesStore.getState().openFile(joinPath(root, location.path), { from: location.from, to: location.to })}
            >
              {line}
            </button>
          ) : line}
          {index < lines.length - 1 ? "\n" : null}
        </Fragment>
      );
    });
  }, [stripped.text, workspacePath]);
  return (
    <div className="group -mr-1.5 ml-auto flex w-full min-w-0 flex-col items-end">
      {stripped.agentName && (
        <AgentBadge
          name={stripped.agentName}
          icon={stripped.agentIcon}
          botId={stripped.botId}
        />
      )}
      <div className="flex w-fit min-w-0 max-w-[72%] flex-col rounded-xl bg-bubble-user px-3.5 py-2.5 text-left text-body-regular whitespace-pre-wrap [overflow-wrap:anywhere] text-text-white max-md:max-w-[85%]">
        <CollapsibleMessage>
          {message.images && message.images.length > 0 && (
            <MessageImages images={message.images} />
          )}
          {renderedText}
        </CollapsibleMessage>
      </div>
      {/* 复制用 strip 之后的**显示文本**（`stripped.text`），与改动前的 UserMessageCopy
          一致；而分叉锚点用 `message.text` 原文——后端要拿它算 sha256 与转录本比对，
          转录本里含 sendPrompt 追加的 agent 区块。两者**故意不同源，不要"统一"**：
          改成原文复制会让用户把 agent 区块一起复制走，改成 strip 文本做锚点则后端
          定位不到该轮。用户气泡只有复制（hover 出现），没有分叉入口。 */}
      <UserCopyActions text={stripped.text} />
    </div>
  );
}

export const MessageRow = memo(function MessageRow({
  message,
  workspacePath,
  turnFinal,
  forkAnchor,
  turnLive = false,
  turnStartSeq = null,
  alwaysShowMeta = false,
  sessionRemote = false,
  forkPending = false,
}: {
  message: Message;
  workspacePath: string;
  turnFinal: boolean;
  /** 这条消息的分叉锚点（`resolveForkAnchors` 预先算好）。`null` 表示这条消息
   *  回溯不到「该轮的用户消息」——此时不显示分叉入口，而不是猜一个位置。 */
  forkAnchor?: ForkAnchorTarget | null;
  /** 本轮还在流式：分叉入口保留占位但禁用。 */
  turnLive?: boolean;
  /** 当前轮首行的 seq；`null` 时只认 `message.live`。 */
  turnStartSeq?: number | null;
  /** 开启「始终显示回复明细」时常驻显示元信息；默认关闭（悬停显形）。 */
  alwaysShowMeta?: boolean;
  /** 会话目录里的远程标记（远程会话不分叉）；由时间线取一次往下传，避免每行
   *  各自订阅会话目录、在每个流式 flush 里重扫一遍。 */
  sessionRemote?: boolean;
  /** 这个来源会话有一次分叉在飞（防重入）；同样由时间线取一次。 */
  forkPending?: boolean;
}) {
  // Hooks must run before any early return below, or the hook count changes
  // between a card row and a chat row.
  const scoped = useScopedSession();
  const forkSession = useChatStore((s) => s.forkSession);
  const requestFork = useCallback(
    (anchorText: string, seqHint: number, tailOccurrence: number) => {
      if (!scoped?.sessionId) return;
      void forkSession(scoped.engine, scoped.sessionId, scoped.workspacePath, {
        userTextSha256: sha256Hex(anchorText),
        seqHint,
        // 从尾部数的同文本序号：后端据此精确定位，不吃 seq 漂移。
        tailOccurrence,
      });
    },
    [forkSession, scoped?.engine, scoped?.sessionId, scoped?.workspacePath],
  );
  if (message.role === "grant") {
    // Permission-denial card: actionable directory grant, not a chat bubble.
    return <GrantCard message={message} />;
  }
  if (message.role === "question") {
    // The interaction lives in the dock above the composer; the timeline
    // keeps only the placeholder / settled history row.
    return <QuestionRecord message={message} />;
  }
  if (message.role === "plan_review") {
    // Plan preview & approval card: one row per planId+revision; the
    // decision actions live in the dock, settled rows stay as history.
    return <PlanReviewCard message={message} workspacePath={workspacePath} />;
  }
  // 分叉入口只出现在**助手**消息下方，且只挂在本轮最后一个分段上：同轮各分段
  // 解析到的是同一个锚点，`TimelineRowView` 只给 `turnFinal` 行传入口（其余传
  // null）。用户气泡没有入口（见 `UserCopyActions`）。
  const forkTarget = forkAnchor ?? null;
  // 可见性只看"能否定位到这一轮"，**不**看这一轮有没有文本：纯图片轮定位得到但没有
  // 可用的文本摘要，那是"不可用"（置灰 + 说明），不是"看不见"。
  const showFork = forkTarget !== null;
  // 「本轮还在流式」的**唯一**判据：复制禁用、分叉禁用与元信息抑制共用它，
  // 避免几处各写一份而漂移。
  // 「本轮还在流式」只对**正在输出的这一轮**成立：`turnLive` 是会话级标志（整段时间
  // 都为 true），直接拿它判断会把**所有历史轮**的复制/分叉一起禁用、也会把历史已完成
  // 回复的元信息藏掉。所以还要看这一行是否属于当前轮。
  // `message.live` 由 store 打在真正增长的那一行上，最准。
  const inCurrentTurn = turnStartSeq != null && message.seq >= turnStartSeq;
  // A stale `live` bit on a settled historical row must not hide its footer
  // once a later turn is active. When the active turn boundary is known,
  // scope both live signals to that turn; standalone rows still use their
  // own live bit.
  const messageLive = turnStartSeq == null
    ? message.live === true
    : inCurrentTurn && (message.live === true || turnLive);
  // 可见 ≠ 可用：流式期间、远程 / 不支持的引擎、纯图片轮、以及这次分叉还在飞，都只
  // 置灰（保留占位，见 ForkButton 的注释）。`scoped?.engine ?? ""` 不在白名单里，
  // 所以"没有会话可归属"时也是禁用态，而不是一颗点了没反应的活按钮。
  const forkUnavailable = showFork
    ? forkUnavailableReason({
        engine: scoped?.engine ?? "",
        remote: sessionRemote,
        imageOnly: !forkTarget.text.trim(),
        live: messageLive,
        pending: forkPending,
      })
    : null;
  const onFork = () =>
    forkTarget && forkTarget.text.trim() && requestFork(forkTarget.text, forkTarget.seq, forkTarget.tail);
  if (message.role === "user") {
    return <UserMessageRow message={message} workspacePath={workspacePath} />;
  }
  return (
    <div className="group flex flex-col text-left">
      <Markdown text={message.text} workspacePath={workspacePath} streaming={message.live} />
      {/* 复制常驻、分叉悬停显形，元信息默认悬停（可切常驻）（design §4.3.1）。分叉入口由 `TimelineRowView`
          只发给本轮最后一个分段——同轮各分段解析出来的是同一个锚点。 */}
      <div className="mt-1 flex flex-wrap items-center gap-2">
        <MessageActions
          text={message.text}
          live={messageLive}
          showFork={showFork}
          forkUnavailable={forkUnavailable}
          onFork={onFork}
        />
        {turnFinal && !messageLive && <MessageMeta message={message} alwaysVisible={alwaysShowMeta} />}
      </div>
    </div>
  );
});

/** 对话内搜索（⌘F / Ctrl+F）：匹配走数据层（全量行，含未挂载的），
 * 高亮走 DOM（Custom Highlight API，仅已挂载行），互不改渲染管线。 */
function useTimelineSearch({
  rows,
  scrollRef,
  virtualizer,
  atBottomRef,
  userPausedRef,
  clearTurnSelection,
  onNavigate,
}: {
  rows: TimelineRow[];
  scrollRef: RefObject<HTMLDivElement | null>;
  virtualizer: Virtualizer<HTMLDivElement, Element>;
  atBottomRef: MutableRefObject<boolean>;
  userPausedRef: MutableRefObject<boolean>;
  clearTurnSelection: () => void;
  onNavigate: () => void;
}) {
  const [searchOpen, setSearchOpen] = useState(false);
  // A send supersedes the previous search jump. Keep counting and painting
  // matches, but don't navigate on a late page, optimistic row or delta.
  const [navigateSearch, setNavigateSearch] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchCursor, setSearchCursor] = useState(0);
  const [searchRevision, setSearchRevision] = useState(0);
  const [searchCaseSensitive, setSearchCaseSensitive] = useState(false);
  const [searchWholeWord, setSearchWholeWord] = useState(false);
  const [searchUseRegex, setSearchUseRegex] = useState(false);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  // 快捷键是开关：再按一次关闭（而不是浏览器式的重新聚焦）。Ref written
  // in an effect so render stays pure; the shortcut only fires post-commit.
  const searchOpenRef = useRef(false);
  useEffect(() => {
    searchOpenRef.current = searchOpen;
  }, [searchOpen]);
  useEffect(
    () =>
      registerShortcutHandler("chatSearch", () => {
        // 对话面可能只是保活挂载（文件/浏览器等中心面在视）。不可见时让位，
        // 否则 ⌘F 会在看不到的对话里开关搜索（Markdown 预览的搜索同时点亮）。
        const el = scrollRef.current;
        if (!el || getComputedStyle(el).visibility === "hidden") return;
        if (searchOpenRef.current) {
          setSearchOpen(false);
          return;
        }
        onNavigate();
        setNavigateSearch(true);
        setSearchOpen(true);
        requestAnimationFrame(() => {
          searchInputRef.current?.focus();
          searchInputRef.current?.select();
        });
      }),
    [scrollRef, onNavigate],
  );
  const searchMatches = useMemo(
    () =>
      searchOpen
        ? findTimelineMatches(rows, searchQuery, {
            caseSensitive: searchCaseSensitive,
            wholeWord: searchWholeWord,
            regexp: searchUseRegex,
          })
        : [],
    [searchOpen, rows, searchQuery, searchCaseSensitive, searchWholeWord, searchUseRegex],
  );
  // 流式追加可能让命中总数变化；光标只钳位不重置，保留用户的浏览位置。
  const safeCursor =
    searchMatches.length > 0
      ? Math.min(searchCursor, searchMatches.length - 1)
      : 0;
  const currentSearchRow =
    searchMatches.length > 0 ? searchMatches[safeCursor].rowIndex : null;
  // 当前命中是所在行内的第几处：同一行有多个命中时，行号不变，必须靠它
  // 找到要滚动到的那个 Range。行内总数用来核对 DOM 上画出的命中是否一一
  // 对应（见 paintSearchHighlights）。
  const { occurrence: currentRowOccurrence, total: currentRowTotal } = useMemo(() => {
    if (currentSearchRow === null) return { occurrence: 0, total: 0 };
    const first = searchMatches.findIndex((match) => match.rowIndex === currentSearchRow);
    if (first < 0) return { occurrence: 0, total: 0 };
    let end = first;
    while (end < searchMatches.length && searchMatches[end].rowIndex === currentSearchRow) end++;
    return { occurrence: safeCursor - first, total: end - first };
  }, [currentSearchRow, searchMatches, safeCursor]);
  const processMatch = useMemo(() => {
    if (currentSearchRow === null) return undefined;
    const row = rows[currentSearchRow];
    if (row.kind !== "process") return undefined;
    return processMatchRange(row.items, searchMatches[safeCursor]);
  }, [currentSearchRow, rows, safeCursor, searchMatches]);
  const currentSearchItem = processMatch?.first;
  const processSearchTarget = useMemo<ProcessSearchTarget | undefined>(
    () => !navigateSearch || currentSearchItem === undefined ? undefined : {
      itemIndex: currentSearchItem,
      requestKey: JSON.stringify([currentSearchRow, currentSearchItem, searchQuery, safeCursor, searchRevision]),
    },
    [navigateSearch, currentSearchRow, currentSearchItem, searchQuery, safeCursor, searchRevision],
  );
  const navigateToMatch = () => {
    onNavigate();
    setNavigateSearch(true);
    setSearchRevision((value) => value + 1);
  };
  const resetSearchCursor = () => {
    setSearchCursor(0);
    navigateToMatch();
  };
  const handleSearchQuery = (value: string) => {
    setSearchQuery(value);
    resetSearchCursor();
  };
  const handleSearchCaseSensitive = (value: boolean) => {
    setSearchCaseSensitive(value);
    resetSearchCursor();
  };
  const handleSearchWholeWord = (value: boolean) => {
    setSearchWholeWord(value);
    resetSearchCursor();
  };
  const handleSearchRegex = (value: boolean) => {
    setSearchUseRegex(value);
    resetSearchCursor();
  };
  const gotoNextMatch = () => {
    navigateToMatch();
    if (searchMatches.length > 0)
      setSearchCursor((safeCursor + 1) % searchMatches.length);
  };
  const gotoPrevMatch = () => {
    navigateToMatch();
    if (searchMatches.length > 0)
      setSearchCursor(
        (safeCursor - 1 + searchMatches.length) % searchMatches.length,
      );
  };
  // A growing regexp match may reach another thought. Keep navigation stable
  // on ordinary text deltas, even when the in-item offsets change.
  const lastItemIndex = processMatch?.last;
  const processRangeTarget = useMemo(() => {
    if (!processSearchTarget || lastItemIndex === processSearchTarget.itemIndex) return processSearchTarget;
    return {
      ...processSearchTarget,
      lastItemIndex,
      requestKey: `${processSearchTarget.requestKey}:${lastItemIndex}`,
    };
  }, [processSearchTarget, lastItemIndex]);
  // 搜索跳转即用户阅读意图：暂停尾部跟随，流式追加不再把视口拽回底部
  // （回到底部按钮/向下滚到底会恢复跟随）。
  useEffect(() => {
    if (!navigateSearch) return;
    // A query with no results must not turn a later stream or remote
    // message into a navigation command. Next/previous re-arms it.
    if (currentSearchRow == null) {
      setNavigateSearch(false);
      return;
    }
    clearTurnSelection();
    userPausedRef.current = true;
    atBottomRef.current = false;
    virtualizer.scrollToIndex(currentSearchRow, { align: "auto" });
  }, [navigateSearch, searchRevision, currentSearchRow, processSearchTarget, virtualizer, userPausedRef, atBottomRef, clearTurnSelection]);
  // 命中底色：虚拟列表挂载/卸载与流式增改都会触发重绘；rAF 合帧。
  // 仅在“跳到另一处命中”时滚动一次：流式重绘不能反复把视口拽回命中。
  const lastScrolledSearchKeyRef = useRef<string | null>(null);
  useEffect(() => {
    const el = scrollRef.current;
    if (!searchOpen || !el || !searchHighlightSupported()) {
      lastScrolledSearchKeyRef.current = null;
      return;
    }
    // searchRevision bumps on every query change and next/prev, so returning
    // to an earlier match (or stepping a single match) scrolls again.
    const searchKey = [
      searchRevision,
      searchQuery,
      safeCursor,
      searchCaseSensitive,
      searchWholeWord,
      searchUseRegex,
    ].join("\u0000");
    let raf = 0;
    const paint = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        const active = paintSearchHighlights(
          el,
          searchQuery,
          currentSearchRow,
          {
            caseSensitive: searchCaseSensitive,
            wholeWord: searchWholeWord,
            regexp: searchUseRegex,
          },
          currentRowOccurrence,
          currentRowTotal,
          processMatch,
        );
        // 行刚被虚拟器挂载时 Range 还不存在；MutationObserver 会再画一次。
        if (navigateSearch && lastScrolledSearchKeyRef.current !== searchKey) {
          if (active) {
            lastScrolledSearchKeyRef.current = searchKey;
            scrollMatchIntoView(el, active);
          } else if (
            currentSearchRow !== null &&
            el.querySelector(`[data-index="${currentSearchRow}"]`)
          ) {
            // 行已挂载却定位不到具体词（DOM 与数据计数对不上）：这一跳只按行
            // 定位，也记为已处理，之后流式重绘让计数对上时不再晚到地抢视口。
            lastScrolledSearchKeyRef.current = searchKey;
          }
        }
      });
    };
    paint();
    const observer = new MutationObserver(paint);
    observer.observe(el, {
      childList: true,
      subtree: true,
      characterData: true,
    });
    return () => {
      cancelAnimationFrame(raf);
      observer.disconnect();
      clearSearchHighlights();
    };
  }, [
    searchOpen,
    navigateSearch,
    searchQuery,
    currentSearchRow,
    currentRowOccurrence,
    currentRowTotal,
    processMatch,
    safeCursor,
    searchRevision,
    searchCaseSensitive,
    searchWholeWord,
    searchUseRegex,
    scrollRef,
  ]);
  // Esc 关闭不能依赖焦点：点过时间线/按钮后焦点可能已经离开查找框。只在
  // 对话面可见时监听，并让已经处理过 Esc 的弹层（defaultPrevented）优先。
  useEffect(() => {
    if (!searchOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      const el = scrollRef.current;
      if (!el || getComputedStyle(el).visibility === "hidden") return;
      setSearchOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [searchOpen, scrollRef]);
  return {
    searchOpen,
    setSearchOpen,
    setNavigateSearch,
    searchQuery,
    handleSearchQuery,
    searchCaseSensitive,
    handleSearchCaseSensitive,
    searchWholeWord,
    handleSearchWholeWord,
    searchUseRegex,
    handleSearchRegex,
    safeCursor,
    matchCount: searchMatches.length,
    currentSearchRow,
    processSearchTarget: processRangeTarget,
    gotoNextMatch,
    gotoPrevMatch,
    searchInputRef,
  };
}

export const MessageTimeline = memo(function MessageTimeline({
  session,
  streaming,
  onLoadEarlier,
  workspacePath,
  visible = true,
}: {
  session: SessionState;
  streaming: boolean;
  onLoadEarlier: () => void;
  workspacePath: string;
  /** Whether this timeline is the active visible tab inside a keep-alive stack. */
  visible?: boolean;
}) {
  const { t } = useTranslation();
  const thinkingAutoCollapse = useChatStore((s) => s.thinkingAutoCollapse);
  const thinkingDefaultCollapsed = useChatStore((s) => s.thinkingDefaultCollapsed);
  const alwaysShowReplyDetails = useChatStore((s) => s.alwaysShowReplyDetails);
  const wideLayout = useChatStore((s) => s.wideLayout);
  // 分叉入口的可用性在这里取一次再往下传（而不是每行各订阅一次）：会话目录
  // 是长列表，逐行订阅会在每个流式 flush 里重扫一遍。
  const scoped = useScopedSession();
  const sessionRemote = useChatStore((s) => {
    const engine = scoped?.engine;
    const sessionId = scoped?.sessionId;
    if (!engine || !sessionId) return false;
    return s.sessions.some(
      (meta) =>
        meta.engine === engine && meta.sessionId === sessionId && meta.remote === true,
    );
  });
  const activeSessionKey = scoped
    ? sessionKey(scoped.engine, scoped.sessionId, scoped.workspacePath)
    : null;
  const forkPending = useChatStore(
    (s) => activeSessionKey !== null && s.forkingByKey[activeSessionKey] === true,
  );
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const buildTimeline = useMemo(createTimelineRowsBuilder, []);
  const { layout, rows: currentRows } = useMemo(
    () => buildTimeline(session.messages), [buildTimeline, session.messages],
  );
  // 结构快照里的消息与行成对使用（分叉锚点按消息对象查找）。正文与思考的
  // 增量不影响用户锚点、行键和分组。渲染、搜索和跟随滚动则始终读取最新内容。
  const { messages: items, rows } = layout;
  const forkAnchors = useMemo(() => resolveForkAnchors(items), [items]);
  // Anchor rail: one dash per user message (reference: messageAnchors).
  const buildAnchorRows = useMemo(createAnchorRowsBuilder, []);
  const anchors = useMemo(() => buildAnchorRows(rows), [buildAnchorRows, rows]);
  // Per-timeline, not a module singleton: ChatConversation remounts this
  // with key={sessionKey}, so a tab switch gets a fresh set. Prime from
  // the first snapshot that already has rows so history / tab-open does
  // not replay height 0→auto. Do not lock an empty set — loading failure
  // and load-earlier both flip `session.loading`, and an empty new chat
  // must still animate the first live tools.
  const [seenTools] = useState(() => new Set<string>(collectToolKeys(rows)));
  const [primed, setPrimed] = useState(() => rows.length > 0);
  if (!primed && rows.length > 0) {
    for (const key of collectToolKeys(rows)) seenTools.add(key);
    setPrimed(true);
  }
  // Key of the last process row — the one that stays expanded by default.
  const lastProcessKey = useMemo(() => {
    for (let i = rows.length - 1; i >= 0; i--) {
      if (rows[i].kind === "process") return rowKey(rows[i]);
    }
    return null;
  }, [rows]);
  // Whether assistant text follows a process run inside its own request. That is
  // when the run may fold (setting on): folding on a thinking-settled edge hides
  // a process whose tools are still running. Same turn model as the footer
  // (`answeredRunSeqs`): a compaction summary between the tools and the reply
  // does not end the request, while a hidden resume nudge does — the row-level
  // scan used to clear on any curtain and reopen a folded run (#1618 review).
  const processAnswered = useMemo(() => {
    // Structure-only: roles and seqs never change on a text-only flush, so
    // taking the layout snapshot keeps the streaming path O(1) (row and layout
    // lengths always match — `updateTail` only replaces tail elements).
    const answeredSeqs = answeredRunSeqs(layout.messages);
    // firstSeq keeps the panel stable. Its last step owns the fold decision
    // when a hidden resume request separates tools in the same panel.
    return layout.rows.map(
      (row) => row.kind === "process" && answeredSeqs.has(row.lastSeq),
    );
  }, [layout]);
  // Live stream rows are ordinary rows that grow in place; the only extra
  // tail item is the turn-status indicator below them.
  // The tail indicator stays mounted AND visible for the whole turn — a
  // constant status anchor below the growing rows. Hiding it while content
  // grew made every idle ↔ growing transition read as disconnect/reconnect:
  // the status line kept popping in and out at each tool call and pause.
  // The reply footer (copy + time + usage) only makes sense once the turn
  // settles: while streaming, mid-turn segments (kimi multi-message replies)
  // are not the final word.
  const turnLive = streaming;
  // A second client can see a run's output before its prompt. Recompute from
  // the current layout because a late first page can renumber the live rows.
  const turnStart = useMemo(
    () => streaming ? turnStartIndex(items, session.observedTurn) : null,
    [items, streaming, session.observedTurn],
  );
  const turnStartSeq = turnStart == null ? null : items[turnStart]?.seq ?? null;
  const compactCommandSeq = session.compaction?.automatic === false && turnStart != null
    ? items[turnStart - 1]?.seq : undefined;
  // The tail item is the turn-status indicator (or the grey compaction line).
  // A compaction keeps it mounted even between sends, so the line does not
  // blink out in the gap between the compact turn and the resume turn.
  const count = rows.length + (streaming || session.compaction ? 1 : 0);

  // TanStack invalidates measurements when this callback changes identity.
  const getItemKey = useCallback(
    (index: number) => index < rows.length ? rowKey(rows[index]) : "streaming-tail",
    [rows],
  );
  const virtualizer = useVirtualizer({
    count,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 160,
    overscan: 4,
    // Keep the visible row by key when an earlier history page arrives.
    anchorTo: "end",
    // End anchoring also pins row resizes within this distance. A negative
    // threshold disables that pin; useTailPin alone owns follow/pause intent.
    scrollEndThreshold: -1,
    // Start near the estimated tail on cold mounts so the first commit avoids
    // parsing the oldest rows only for useTailPin to discard them.
    initialOffset: () => (count > 0 ? Math.max(0, count * 160 - 800) : 0),
    getItemKey,
  });

  const sendFollow = useContext(SendFollowContext);
  const navigation = useRef(0);
  const onNavigate = useCallback(() => { navigation.current++; }, []);
  const {
    atBottomRef,
    userPausedRef,
    isFollowing,
    scrollToBottom,
    resumeFollow,
    restoreScrollTop,
    scrollToEdge,
  } = useScrollFollow({ scrollRef, onNavigate });
  const { activeAnchorId, handleScrollToAnchor, clearTurnSelection } = useAnchorRailScroll({
    scrollRef,
    anchors,
    onNavigate,
    virtualizer,
    rowCount: rows.length,
    visible,
    atBottomRef,
    userPausedRef,
  });
  const {
    searchOpen,
    setSearchOpen,
    setNavigateSearch,
    searchQuery,
    handleSearchQuery,
    searchCaseSensitive,
    handleSearchCaseSensitive,
    searchWholeWord,
    handleSearchWholeWord,
    searchUseRegex,
    handleSearchRegex,
    safeCursor,
    matchCount,
    currentSearchRow,
    processSearchTarget,
    gotoNextMatch,
    gotoPrevMatch,
    searchInputRef,
  } = useTimelineSearch({
    rows: currentRows, scrollRef, virtualizer, atBottomRef, userPausedRef, clearTurnSelection, onNavigate,
  });

  useLayoutEffect(() => {
    if (!visible || !sendFollow) return;
    const prepare: PrepareFollow = () => {
      // Block passive search jumps before the optimistic row is inserted.
      setNavigateSearch(false);
      // Only the initiating pane can resume. Observed runs, automatic
      // compaction and optimistic rows also set turnStartedAt.
      const request = ++navigation.current;
      return () => {
        if (navigation.current !== request) return;
        clearTurnSelection();
        resumeFollow();
      };
    };
    sendFollow.current = prepare;
    return () => {
      navigation.current++;
      if (sendFollow.current === prepare) sendFollow.current = null;
    };
  }, [visible, sendFollow, setNavigateSearch, clearTurnSelection, resumeFollow]);

  useTailPin({
    scrollRef,
    count,
    items: session.messages,
    streaming,
    isFollowing,
    scrollToBottom,
  });

  // Preserve exact scrollTop across keep-alive hide/reveal (the DOM and
  // virtualizer measurements stay mounted). Tabs evicted past the LRU cap
  // remount fresh at the tail rather than restoring a stale pixel offset.
  const hiddenScrollTopRef = useRef<number | null>(null);
  const prevVisibleRef = useRef(visible);

  useLayoutEffect(() => {
    const prev = prevVisibleRef.current;
    prevVisibleRef.current = visible;
    const el = scrollRef.current;
    if (!el || prev === visible) return;
    if (!visible) {
      hiddenScrollTopRef.current = el.scrollTop;
      return;
    }
    if (isFollowing()) {
      scrollToBottom();
    } else if (
      hiddenScrollTopRef.current !== null &&
      el.scrollTop !== hiddenScrollTopRef.current
    ) {
      restoreScrollTop(hiddenScrollTopRef.current);
    }
  }, [visible, isFollowing, scrollToBottom, restoreScrollTop]);
  useLoadEarlier({
    scrollRef,
    visible,
    nextBefore: session.nextBefore,
    onLoadEarlier,
  });

  const activeModel = useMemo(() => {
    if (session.activeModel) return session.activeModel;
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].model) return items[i].model;
    }
    return null;
  }, [session.activeModel, items]);

  const activeEffort = useMemo(() => {
    if (session.activeEffort) return session.activeEffort;
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].effort) return items[i].effort;
    }
    return null;
  }, [session.activeEffort, items]);

  const activeModelFormatted = useMemo(() => {
    return activeModel
      ? t("chat.metaModel", { model: modelDisplayName(activeModel) })
      : null;
  }, [activeModel, t]);

  const activeEffortFormatted = useMemo(() => {
    if (!activeEffort) return null;
    const key = `chat.effort${activeEffort.charAt(0).toUpperCase() + activeEffort.slice(1).toLowerCase()}`;
    const translated = t(key);
    const effortVal = translated && translated !== key ? translated : activeEffort;
    return t("chat.metaEffort", { effort: effortVal });
  }, [activeEffort, t]);

  // Tokens the reply in flight has spent, in the same "↑in ↓out" shape the
  // settled rows use. `turnUsage` is the run's reports summed (omp per
  // message, codex token_count); engines that report only at the end have
  // nothing until they do. Nothing is estimated from streamed text, so the
  // number is always real.
  const liveUsage = useMemo(
    () => formatUsage(session.turnUsage ?? session.usage),
    [session.turnUsage, session.usage],
  );
  const getAnchorTitle = useCallback(
    (index: number) => t("chat.anchorUserTitle", { index: index + 1 }), [t],
  );

  return (
    <TimelineVisibleContext.Provider value={visible}>
    <div className="relative flex min-h-0 flex-1">
      <MessageAnchorRail
        activeAnchorId={activeAnchorId}
        anchors={anchors}
        navigationLabel={t("chat.anchorNavigation")}
        getFallbackTitle={getAnchorTitle}
        onScrollToAnchor={handleScrollToAnchor}
      />
      <ConversationToc turns={anchors} activeTurnId={activeAnchorId} onJumpToTurn={handleScrollToAnchor} />
      <ScrollControl scrollRef={scrollRef} onJump={(edge) => {
        clearTurnSelection();
        scrollToEdge(edge);
      }} />
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        {session.historyReloadId !== undefined && (
          <div role="status" className="flex shrink-0 items-center justify-center gap-2 py-2 text-caption-1-regular text-text-tertiary">
            <RefreshCw className="size-3.5 animate-refresh-spin motion-reduce:animate-none" aria-hidden />
            {t("chat.sessionRefreshing")}
          </div>
        )}
        {searchOpen && (
          <FindOnlyPanel
            inputRef={searchInputRef}
            placeholder={t("chat.searchPlaceholder")}
            query={searchQuery}
            onQueryChange={handleSearchQuery}
            caseSensitive={searchCaseSensitive}
            onCaseSensitiveChange={handleSearchCaseSensitive}
            wholeWord={searchWholeWord}
            onWholeWordChange={handleSearchWholeWord}
            useRegex={searchUseRegex}
            onUseRegexChange={handleSearchRegex}
            current={matchCount > 0 ? safeCursor + 1 : 0}
            total={matchCount}
            onPrev={gotoPrevMatch}
            onNext={gotoNextMatch}
            onClose={() => setSearchOpen(false)}
          />
        )}
        {/* The rail is absolutely positioned, so its band must be reserved here or
            a narrow window slides the centered column under the dashes. Only when
            the rail actually renders (anchors present) — otherwise the padding
            would be lopsided for no reason. */}
        <div
          ref={scrollRef}
          className={cx(
            "min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-4",
            anchors.length > 0 && MESSAGE_ANCHOR_RAIL_BAND_CLASS,
          )}
        >
          <div data-sentinel className="h-px" />
          {session.nextBefore && (
            <button
              type="button"
              onClick={onLoadEarlier}
              className="mx-auto my-2 block rounded-full bg-background-tertiary-default px-3 py-1 text-caption-1-medium text-text-secondary hover:bg-background-secondary-hover"
            >
              {t("chat.loadEarlier")}
            </button>
          )}
          <div
            data-virtual-inner
            style={{ height: virtualizer.getTotalSize(), position: "relative" }}
            className={timelineColumnClass(wideLayout)}
          >
            {virtualizer.getVirtualItems().map((item) => {
              const isTail = item.index >= rows.length;
              const row = currentRows[item.index];
              return (
                <div
                  key={item.key}
                  data-index={item.index}
                  ref={virtualizer.measureElement}
                  style={{
                    position: "absolute",
                    top: 0,
                    left: 0,
                    width: "100%",
                    transform: `translateY(${item.start}px)`,
                  }}
                  className="py-2"
                >
                  {isTail ? (
                    // A host-sent compaction already shows in place (its /compact
                    // row became the grey line), so the tail only carries the
                    // engine's own mid-turn compaction — a flag with no row.
                    // That curtain stays inside the same trigger as the status
                    // line, so an open run-activity panel survives the switch
                    // and shows the compaction phase.
                    session.compaction && !session.compaction.automatic ? null : (
                      <RunActivityTrigger
                        sessionKey={activeSessionKey}
                        className={session.compaction ? "ml-auto" : undefined}
                      >
                        {session.compaction ? (
                          <CompactionCurtain />
                        ) : (
                          <AgentThinking
                            variant="wave"
                            label={t("chat.thinking")}
                            className="py-2"
                            paused={!visible}
                            startedAt={session.turnStartedAt ?? undefined}
                            durationFormatter={(d) => t("chat.metaDuration", { duration: d })}
                            model={activeModelFormatted}
                            effort={activeEffortFormatted}
                            usage={liveUsage}
                            metaExtra={<ResponseCheckBadge check={session.responseCheck} />}
                            retry={
                              session.retry
                                ? session.retry.max > 0
                                  ? t("chat.retrying", {
                                      attempt: session.retry.attempt,
                                      max: session.retry.max,
                                    })
                                  : t("chat.retryingNoMax", { attempt: session.retry.attempt })
                                : null
                            }
                            retryDetail={session.retry?.message || null}
                          />
                        )}
                      </RunActivityTrigger>
                    )
                  ) : (
                    <TimelineRowView
                      row={row}
                      activeCompactCommand={row.kind === "curtain" && row.seq === compactCommandSeq}
                      workspacePath={workspacePath}
                      turnLive={turnLive}
                      turnStartSeq={turnStartSeq}
                      autoExpand={
                        rowKey(rows[item.index]) === lastProcessKey ||
                        item.index === currentSearchRow
                      }
                      answered={processAnswered[item.index]}
                      thinkingAutoCollapse={thinkingAutoCollapse}
                      thinkingDefaultCollapsed={thinkingDefaultCollapsed}
                      alwaysShowReplyDetails={alwaysShowReplyDetails}
                      seenTools={seenTools}
                      searchTarget={item.index === currentSearchRow ? processSearchTarget : undefined}
                      forkAnchor={forkAnchorFor(rows[item.index], forkAnchors)}
                      sessionRemote={sessionRemote}
                      forkPending={forkPending}
                    />
                  )}
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </div>
    </TimelineVisibleContext.Provider>
  );
});
