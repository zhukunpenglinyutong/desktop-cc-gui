import { parseTextReferenceLocation } from "@/features/files/text-reference";
import { joinPath, useFilesStore } from "@/features/files/store";
import { Fragment, lazy, memo, Suspense, useCallback, useMemo } from "react";
import { useTranslation } from "react-i18next";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import GitFork from "lucide-react/dist/esm/icons/git-fork";
import type { Message } from "@/lib/ipc";
import { useChatStore } from "../store";
import { hasReportedInput, hasReportedOutput, parseUsage } from "../usage";
import { formatTokens } from "@/utils/format-tokens";
import { cx } from "@/utils/cx";
import { useCopied } from "@/hooks/use-copied";
import { sha256Hex } from "@/lib/sha256";
import { useScopedSession } from "../split/session-scope";
import { MessageImages } from "./MessageImages";
import { GrantCard } from "./GrantCard";
import { QuestionRecord } from "./QuestionCard";
import { PlanReviewCard } from "./PlanReviewCard";
import { forkUnavailableReason, type ForkUnavailable } from "../fork";
import { formatDuration } from "./format-duration";
import { turnPerformance } from "./turn-performance";
import { modelDisplayName } from "@/features/chat/model-display-name";
import { ResponseCheckBadge } from "./response-check-badge";
import { CollapsibleMessage } from "./CollapsibleMessage";
import { stripAgentBlock } from "./agent-block";
import { BotAvatarView } from "@/features/bots/bot-avatar";
import { avatarFromLegacyIcon } from "@/features/bots/bot-avatar-model";
import { useBotStore } from "@/features/bots/bot-store";
import { useTimelineVisible } from "./timeline-visibility";
import type { ForkAnchorTarget } from "./timeline-fork-anchors";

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
export function formatUsage(usage: unknown): string | null {
  const u = parseUsage(usage);
  if (!u) return null;
  const input = u.input + u.cacheRead + u.cacheWrite;
  const parts: string[] = [];
  if (input || hasReportedInput(usage)) parts.push(`↑${formatTokens(input)}`);
  if (u.output || hasReportedOutput(usage)) parts.push(`↓${formatTokens(u.output)}`);
  return parts.length ? parts.join(" ") : null;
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

type MessageRowProps = {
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
};

function useForkRequest() {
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
  return { engine: scoped?.engine ?? "", requestFork };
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
}: MessageRowProps) {
  // Hooks must run before any early return below, or the hook count changes
  // between a card row and a chat row.
  const { engine, requestFork } = useForkRequest();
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
        engine,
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
