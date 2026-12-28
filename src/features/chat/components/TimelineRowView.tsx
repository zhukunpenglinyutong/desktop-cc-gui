import { useState, useEffect, memo } from "react";
import { useTranslation } from "react-i18next";
import { type TimelineRow } from "./timeline-rows";
import { ProcessDisclosure, ProcessTextSection, type ProcessExpansionChoices, type ProcessSearchTarget } from "./ProcessDisclosure";
import { displayMessageText, memoryCitationOf } from "../codex-memory-citation";
import type { Message } from "@/lib/ipc";
import { pluginIdFromRegistryKey, timelineRowRegistry, useRegistry } from "@ccgui/plugin-sdk";
import { PluginBoundary } from "@/features/plugins/boundary/PluginBoundary";
import type { ForkAnchorTarget } from "./timeline-fork-anchors";
import { MessageRow } from "./TimelineMessage";

function CodexSummaryCurtain({ message, workspacePath, searchKey }: {
  message: Message;
  workspacePath: string;
  searchKey?: string;
}) {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(searchKey !== undefined);
  useEffect(() => {
    if (searchKey !== undefined) setExpanded(true);
  }, [searchKey]);
  return (
    <>
      <button type="button" className="block w-full cursor-pointer" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
        <CompactionCurtain state="done" />
      </button>
      {expanded && (
        <ProcessTextSection
          title={t("chat.contextSummary")}
          text={displayMessageText(message, "codex")}
          citation={memoryCitationOf(message, "codex")}
          workspacePath={workspacePath}
          itemIndex={0}
        />
      )}
    </>
  );
}

type TimelineRowProps = {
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
  processChoices?: ProcessExpansionChoices;
  searchTarget?: ProcessSearchTarget;
  /** 这一行自己的分叉锚点（`resolveForkAnchors` 预先算好）。**不要**改回传整份
   *  消息列表：它在每次流式 flush 时都是新数组，行级 `memo` 会全部失效。 */
  forkAnchor: ForkAnchorTarget | null;
  /** 远程会话（不分叉）与该来源会话的分叉在飞标记，透传给消息行。 */
  sessionRemote: boolean;
  forkPending: boolean;
};

export const TimelineRowView = memo(function TimelineRowView({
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
  processChoices,
  searchTarget,
  forkAnchor,
  sessionRemote,
  forkPending,
}: TimelineRowProps) {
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
    if (row.summary?.text.trim()) {
      return <CodexSummaryCurtain message={row.summary} workspacePath={workspacePath} searchKey={searchTarget?.requestKey} />;
    }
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
        processId={row.identitySeq ?? row.firstSeq}
        seenTools={seenTools}
        choices={processChoices}
        searchTarget={searchTarget}
        workspacePath={workspacePath}
      />
    );
  }
  return (
    <MessageRow
      message={row.message}
      displayText={row.displayText}
      citation={row.citation}
      citationStats={row.citationStats}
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
