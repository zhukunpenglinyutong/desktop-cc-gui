import { parseTextReferenceLocation } from "@/features/files/text-reference";
import { joinPath, useFilesStore } from "@/features/files/store";
import { Fragment, lazy, memo, Suspense, useCallback, useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { Message } from "@/lib/ipc";
import { useChatStore } from "../store";
import { parseUsage } from "../usage";
import { formatTokens } from "@/utils/format-tokens";
import { cx } from "@/utils/cx";

import { sha256Hex } from "@/lib/sha256";
import { useScopedSession } from "../split/session-scope";
import { MessageImages } from "./MessageImages";
import { GrantCard } from "./GrantCard";
import { QuestionRecord } from "./QuestionCard";
import { PlanReviewCard } from "./PlanReviewCard";
import { forkUnavailableReason } from "../fork";
import { MessageActions, RevertNotice, UserActions } from "./TimelineMessageActions";
import { anchorOfUserRow, type ForkAnchorTarget } from "./turn-anchors";
import { formatDuration } from "./format-duration";
import { modelDisplayName } from "@/features/chat/model-display-name";
import { ResponseCheckBadge } from "./response-check-badge";
import { CollapsibleMessage } from "./CollapsibleMessage";
import { stripAgentBlock } from "./agent-block";
import { BotAvatarView } from "@/features/bots/bot-avatar";
import { avatarFromLegacyIcon } from "@/features/bots/bot-avatar-model";
import { useBotStore } from "@/features/bots/bot-store";
import { useTimelineVisible } from "./timeline-visibility";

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
  if (parts.length === 0 && !check) return null;
  return (
    <span
      className={cx(
        "text-caption-1-regular tabular-nums text-text-tertiary",
        !alwaysVisible && "opacity-0 transition-opacity duration-150 group-hover:opacity-100",
      )}
    >
      {parts.join(" · ")}
      {/* Recorded at settle: the response check outlives the tail indicator. */}
      {check && (
        <span className="ml-1.5 inline-flex items-center align-middle">
          <ResponseCheckBadge check={check} />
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
function UserMessageRow({
  message,
  workspacePath,
  ownTurnAnchor,
  previousTurnAnchor,
  sessionRemote,
  forkPending,
  messageLive,
}: {
  message: Message;
  workspacePath: string;
  ownTurnAnchor: ForkAnchorTarget | null;
  previousTurnAnchor: ForkAnchorTarget | null;
  sessionRemote: boolean;
  forkPending: boolean;
  messageLive: boolean;
}) {
  const scoped = useScopedSession();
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
          定位不到该轮。编辑/撤回同样用 `message.text` 原文算锚点，跟分叉一个来源，
          理由相同。 */}
      <UserActions
        text={stripped.text}
        images={message.images ?? []}
        ownTurnAnchor={ownTurnAnchor ?? (scoped?.sessionId ? anchorOfUserRow(message, 0) : null)}
        previousTurnAnchor={previousTurnAnchor}
        engine={scoped?.engine ?? ""}
        sessionId={scoped?.sessionId ?? null}
        workspacePath={scoped?.workspacePath ?? workspacePath}
        sessionRemote={sessionRemote}
        forkPending={forkPending}
        messageLive={messageLive}
      />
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
  /** 编辑/撤回用：这条消息自己这一轮的锚点（用户行就是它自己）；不按
   *  turnFinal 置空。只有 message.role === "user" 时才会用到。 */
  ownTurnAnchor?: ForkAnchorTarget | null;
  /** 编辑/撤回用：这条消息所属那一轮**之前**一轮的锚点（Fork 截断点）。
   *  `null` 表示这是会话第一轮，没有更早一轮可以当分叉点。 */
  revertAnchor?: ForkAnchorTarget | null;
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
  ownTurnAnchor = null,
  revertAnchor = null,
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
  const messageLive = message.live === true || (turnLive && inCurrentTurn);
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
  if (message.role === "revert_notice") return <RevertNotice />;
  if (message.role === "user") {
    return (
      <UserMessageRow
        message={message}
        workspacePath={workspacePath}
        ownTurnAnchor={ownTurnAnchor}
        previousTurnAnchor={revertAnchor}
        sessionRemote={sessionRemote}
        forkPending={forkPending}
        messageLive={messageLive || turnLive}
      />
    );
  }
  return (
    <div className="group flex flex-col text-left">
      <Markdown text={message.text} workspacePath={workspacePath} streaming={message.live} />
      {/* 复制常驻、分叉悬停显形，元信息默认悬停（可切常驻）（design §4.3.1）。分叉入口由 `TimelineRowView`
          只发给本轮最后一个分段——同轮各分段解析出来的是同一个锚点。 */}
      <div className="mt-1 flex items-center gap-2">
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
