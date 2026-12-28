import { memo, useCallback, useContext, useLayoutEffect, useRef, type MutableRefObject } from "react";
import { useTranslation } from "react-i18next";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import type { SessionState } from "../store";
import { timelineColumnClass } from "../chat-column";
import { cx } from "@/utils/cx";
import { MESSAGE_ANCHOR_RAIL_BAND_CLASS, MessageAnchorRail } from "./MessageAnchorRail";
import { ConversationToc } from "./ConversationToc";
import { rowKey } from "./timeline-rows";
import { SendFollowContext, type PrepareFollow } from "./send-follow";
import { useScrollFollow, useTailPin } from "./use-scroll-follow";
import { ScrollControl } from "./ScrollControl";
import { useAnchorRailScroll } from "./use-anchor-rail-scroll";
import { useLoadEarlier } from "./use-load-earlier";
import { TimelineVisibleContext } from "./timeline-visibility";
import { FindOnlyPanel } from "@/components/base/find-panel/find-only-panel";
import { forkAnchorFor } from "./timeline-fork-anchors";
import { useTimelineModel, useTimelineOptions, useTimelineVirtualizer } from "./use-timeline-model";
import { useTimelineSearch } from "./use-timeline-search";
import { TimelineRowView } from "./TimelineRowView";
import { TimelineTail } from "./TimelineTail";

export { resolveForkAnchors, type ForkAnchorTarget } from "./timeline-fork-anchors";
export { CompactionCurtain } from "./TimelineRowView";
export { MessageRow } from "./TimelineMessage";

type TimelineProps = {
  session: SessionState;
  streaming: boolean;
  onLoadEarlier: () => void;
  workspacePath: string;
  /** Whether this timeline is the active visible tab inside a keep-alive stack. */
  visible?: boolean;
};

type TimelineModel = ReturnType<typeof useTimelineModel>;
type TimelineOptions = ReturnType<typeof useTimelineOptions>;
type TimelineVirtualizer = ReturnType<typeof useTimelineVirtualizer>;
type Viewport = MutableRefObject<HTMLDivElement | null>;

function useKeepAlivePosition(
  scrollRef: Viewport,
  visible: boolean,
  { isFollowing, scrollToBottom, restoreScrollTop }: ReturnType<typeof useScrollFollow>,
) {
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
}

function useTimelineNavigation(
  scrollRef: Viewport,
  virtualizer: TimelineVirtualizer,
  { anchors, rows, currentRows, count }: TimelineModel,
  { session, streaming, onLoadEarlier, visible = true }: TimelineProps,
) {
  const sendFollow = useContext(SendFollowContext);
  const navigation = useRef(0);
  const onNavigate = useCallback(() => { navigation.current++; }, []);
  const follow = useScrollFollow({ scrollRef, onNavigate });
  const { atBottomRef, userPausedRef, isFollowing, scrollToBottom, resumeFollow, scrollToEdge } = follow;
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
  const search = useTimelineSearch({
    rows: currentRows, scrollRef, virtualizer, atBottomRef, userPausedRef, clearTurnSelection, onNavigate,
  });
  const { setNavigateSearch } = search;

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

  useKeepAlivePosition(scrollRef, visible, follow);
  useLoadEarlier({
    scrollRef,
    visible,
    nextBefore: session.nextBefore,
    onLoadEarlier,
  });
  return { activeAnchorId, handleScrollToAnchor, clearTurnSelection, scrollToEdge, search };
}

function VirtualRows({ virtualizer, model, options, search, session, visible, workspacePath }: {
  virtualizer: TimelineVirtualizer;
  model: TimelineModel;
  options: TimelineOptions;
  search: ReturnType<typeof useTimelineSearch>;
  session: SessionState;
  visible: boolean;
  workspacePath: string;
}) {
  const { rows, currentRows, forkAnchors, seenTools, codex, processChoices, lastProcessKey, processAnswered, turnLive, turnStartSeq, compactCommandSeq } = model;
  const { thinkingAutoCollapse, thinkingDefaultCollapsed, alwaysShowReplyDetails, wideLayout, sessionRemote, forkPending } = options;
  const { currentSearchRow, processSearchTarget } = search;
  return (
    <div
      data-virtual-inner
      style={{ height: virtualizer.getTotalSize(), position: "relative" }}
      className={timelineColumnClass(wideLayout)}
    >
      {virtualizer.getVirtualItems().map((item) => {
        const isTail = item.index >= rows.length;
        const row = currentRows[item.index];
              const codexProcess = codex && row?.kind === "process";
              const rowTurnLive = codexProcess
                ? turnLive && (turnStartSeq !== null && row.lastSeq >= turnStartSeq)
                : turnLive;
              const activeCodexProcess = codexProcess && rowTurnLive;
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
              <TimelineTail
                session={session}
                activeSessionKey={options.activeSessionKey}
                items={model.items}
                visible={visible}
              />
            ) : (
              <TimelineRowView
                row={row}
                activeCompactCommand={row.kind === "curtain" && row.seq === compactCommandSeq}
                workspacePath={workspacePath}
                      turnLive={rowTurnLive}
                turnStartSeq={turnStartSeq}
                autoExpand={
                        activeCodexProcess ||
                        (codexProcess && !thinkingAutoCollapse) ||
                        (rowKey(row!) === lastProcessKey && (!turnLive || rowTurnLive)) ||
                  item.index === currentSearchRow
                }
                      answered={activeCodexProcess ? false : processAnswered[item.index]}
                thinkingAutoCollapse={thinkingAutoCollapse}
                thinkingDefaultCollapsed={thinkingDefaultCollapsed}
                alwaysShowReplyDetails={alwaysShowReplyDetails}
                seenTools={seenTools}
                      processChoices={codexProcess ? processChoices : undefined}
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
  );
}

export const MessageTimeline = memo(function MessageTimeline(props: TimelineProps) {
  const { session, streaming, onLoadEarlier, workspacePath, visible = true } = props;
  const { t } = useTranslation();
  const options = useTimelineOptions();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const model = useTimelineModel(session, streaming);
  const { anchors } = model;
  const virtualizer = useTimelineVirtualizer(scrollRef, model);
  const {
    activeAnchorId, handleScrollToAnchor, clearTurnSelection, scrollToEdge, search,
  } = useTimelineNavigation(scrollRef, virtualizer, model, props);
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
          {search.panel && <FindOnlyPanel {...search.panel} placeholder={t("chat.searchPlaceholder")} />}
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
            <VirtualRows
              virtualizer={virtualizer}
              model={model}
              options={options}
              search={search}
              session={session}
              visible={visible}
              workspacePath={workspacePath}
            />
          </div>
        </div>
      </div>
    </TimelineVisibleContext.Provider>
  );
});
