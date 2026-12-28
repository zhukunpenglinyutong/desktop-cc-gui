import { startTransition, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { MarkdownRendererDef } from "@ccgui/plugin-sdk";
import { useLiveMarkdownText } from "@/hooks/use-throttled";
import { useTimelineVisible } from "./timeline-visibility";
import { useLiveReveal } from "./use-live-reveal";
import { planLiveMarkdown, type LiveMarkdown } from "./live-markdown";
import { prepareMathText } from "./math-delimiters";
import { splitMarkdown } from "./markdown-chunks";

/** Above this size a single ReactMarkdown tree is split into independent
 *  ~8k-char chunk trees: live streaming only re-parses the growing tail chunk
 *  (earlier memoized chunks stay untouched), and settled historical replies
 *  mount their chunks progressively across frames. */
export const PROGRESSIVE_MARKDOWN_FROM = 16_000;

/** Let the plain snapshot paint before the transition starts parsing. */
export function afterPaint(callback: () => void): () => void {
  if (typeof requestAnimationFrame === "function") {
    const id = requestAnimationFrame(callback);
    return () => cancelAnimationFrame(id);
  }
  const id = setTimeout(callback, 0);
  return () => clearTimeout(id);
}

function usePreparedMarkdown(text: string) {
  // `\[...\]` / `\(...\)` become the `$` delimiters remark-math knows, and
  // nested `$...$` inside box commands (e.g. `\colorbox{yellow}{$x$}`) must
  // not end remark-math's span early; the prepared text feeds both the plan
  // and the renderer so reveal offsets stay aligned with the DOM.
  const mathText = useMemo(() => prepareMathText(text), [text]);
  const large = text.length > PROGRESSIVE_MARKDOWN_FROM;
  // Above 16k chars, split into independent ~8k-char chunks. During live
  // streaming all chunks stay mounted as rich Markdown so the user never sees
  // formatted text collapse into raw plain text, while `MarkdownChunk` memo
  // keeps settled prefix chunks from re-parsing on each tail flush. For
  // settled historical mounts, paint plain-text placeholders first and mount
  // chunks a couple per frame so opening a huge session never blocks input.
  const chunks = useMemo(
    () => (large ? splitMarkdown(mathText) : []),
    [large, mathText],
  );
  return { mathText, large, chunks };
}

interface HistoryMount {
  mathText: string;
  large: boolean;
  chunkCount: number;
  visible: boolean;
  streaming: boolean;
  revealEnabled: boolean;
}

function useHistoryMount({
  mathText, large, chunkCount, visible, streaming, revealEnabled,
}: HistoryMount) {
  const [markdownReadyFor, setMarkdownReadyFor] = useState<string | null>(null);
  const [visibleChunks, setVisibleChunks] = useState(0);
  useEffect(() => {
    // Returning to a kept timeline must continue from the mounted chunks.
    if (!visible || !large || streaming || revealEnabled || markdownReadyFor === mathText) return;
    let cancelled = false;
    const cancel = afterPaint(() => {
      if (cancelled) return;
      startTransition(() => {
        setVisibleChunks(1);
        setMarkdownReadyFor(mathText);
      });
    });
    return () => {
      cancelled = true;
      cancel();
    };
  }, [visible, large, streaming, revealEnabled, markdownReadyFor, mathText]);
  const showMarkdown = !large || streaming || revealEnabled || markdownReadyFor === mathText;
  const mountedChunks = streaming || revealEnabled ? chunkCount : visibleChunks;
  useEffect(() => {
    if (!visible || streaming || revealEnabled || !showMarkdown || !large || visibleChunks === 0 || visibleChunks >= chunkCount) {
      return;
    }
    let cancelled = false;
    let frame = 0;
    const schedule = (callback: () => void) => {
      if (typeof requestAnimationFrame === "function") {
        frame = requestAnimationFrame(callback);
      } else {
        frame = window.setTimeout(callback, 16);
      }
    };
    const cancel = () => {
      if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(frame);
      else window.clearTimeout(frame);
    };
    const step = () => {
      schedule(() => {
        if (cancelled) return;
        setVisibleChunks((count) => Math.min(count + 2, chunkCount));
        step();
      });
    };
    step();
    return () => {
      cancelled = true;
      cancel();
    };
  }, [visible, streaming, revealEnabled, showMarkdown, large, visibleChunks, chunkCount]);
  return { showMarkdown, mountedChunks };
}

export function useMarkdownSource(
  source: string,
  streaming: boolean,
  contributions: readonly MarkdownRendererDef[],
) {
  const builtInOnly = contributions.length === 0;
  // Flush a pending parse on hide. The first visible snapshot can include
  // background appends and must reach the reveal cursor in the same commit.
  const visible = useTimelineVisible();
  const wasVisible = useRef(visible);
  const text = useLiveMarkdownText(source, streaming && visible && wasVisible.current, builtInOnly);
  // Historical rows need no reveal spans/subscriptions. Once a live row uses
  // them, retain its DOM shape on settle so selection does not jump.
  const [revealEnabled, setRevealEnabled] = useState(streaming);
  if (streaming && !revealEnabled) setRevealEnabled(true);

  const { mathText, large, chunks } = usePreparedMarkdown(text);
  const { showMarkdown, mountedChunks } = useHistoryMount({
    mathText, large, chunkCount: chunks.length, visible, streaming, revealEnabled,
  });

  // Only committed snapshots can seed reuse. External plugins may transform
  // the whole document, so give them a single fresh tree every time.
  const reveal = revealEnabled && !large;
  const committed = useRef<LiveMarkdown>();
  const plan = useMemo(
    () => reveal ? planLiveMarkdown(mathText, contributions.length ? undefined : committed.current) : undefined,
    [mathText, contributions, reveal],
  );
  useLayoutEffect(() => {
    wasVisible.current = visible;
    committed.current = contributions.length ? undefined : plan;
  }, [plan, contributions, visible]);
  // Show already-received text on mount (including virtualizer remounts);
  // smooth only subsequent arrivals, never replay a paragraph from empty.
  const controller = useLiveReveal(plan ?? "", streaming && reveal);
  return {
    text,
    mathText,
    chunks,
    large,
    showMarkdown,
    mountedChunks,
    plan,
    controller,
    builtInOnly,
  };
}
