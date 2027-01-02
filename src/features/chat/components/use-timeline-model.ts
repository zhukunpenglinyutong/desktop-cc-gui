import { useCallback, useMemo, useState, type RefObject } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import type { ProcessExpansionChoices } from "./ProcessDisclosure";
import type { SessionState } from "../store";
import { useChatStore } from "../store";
import { turnStartIndex } from "../internal-rows";
import { useScopedSession } from "../split/session-scope";
import { sessionKey } from "../store/persistence";
import { createAnchorRowsBuilder } from "./timeline-anchors";
import { answeredRunSeqs, createTimelineRowsBuilder, collectToolKeys, rowKey } from "./timeline-rows";
import { resolveForkAnchors } from "./timeline-fork-anchors";

export function useTimelineOptions() {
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
  return {
    thinkingAutoCollapse, thinkingDefaultCollapsed, alwaysShowReplyDetails,
    wideLayout, sessionRemote, activeSessionKey, forkPending,
  };
}

export function useTimelineModel(session: SessionState, streaming: boolean) {
  const scoped = useScopedSession();
  const buildTimeline = useMemo(createTimelineRowsBuilder, []);
  const { layout, rows: currentRows } = useMemo(
    () => buildTimeline(session.messages, { engine: scoped?.engine, streaming }),
    [buildTimeline, session.messages, scoped?.engine, streaming],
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
  const [processChoices] = useState<ProcessExpansionChoices>(() => ({ groups: new Map(), tools: new Set() }));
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
    const answeredSeqs = answeredRunSeqs(layout.messages, scoped?.engine);
    // firstSeq keeps the panel stable. Its last step owns the fold decision
    // when a hidden resume request separates tools in the same panel.
    return layout.rows.map(
      (row) => row.kind === "process" && answeredSeqs.has(row.lastSeq),
    );
  }, [layout, scoped?.engine]);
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

  return {
    items, rows, currentRows, processChoices, forkAnchors, anchors, seenTools, lastProcessKey, processAnswered,
    turnLive, turnStartSeq, compactCommandSeq, count,
    codex: scoped?.engine === "codex",
  };
}

export function useTimelineVirtualizer(
  scrollRef: RefObject<HTMLDivElement | null>,
  { rows, count }: ReturnType<typeof useTimelineModel>,
) {
  // TanStack invalidates measurements when this callback changes identity.
  const getItemKey = useCallback(
    (index: number) => index < rows.length ? rowKey(rows[index]) : "streaming-tail",
    [rows],
  );
  return useVirtualizer({
    count,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 160,
    overscan: 4,
    // Measuring a row above the viewport can notify React while it attaches
    // the row ref. Let that commit finish before rendering the new sizes.
    useFlushSync: false,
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
}
