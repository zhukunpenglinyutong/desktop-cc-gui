import { performanceRecorder } from "@/lib/performance-diagnostics";

// Only the isolated native replay enables these probes. The browser baseline
// keeps its original sampling cost. No commands or production telemetry.
export function startNativeSample() {
  const inner = document.querySelector("[data-virtual-inner]");
  const viewport = inner?.parentElement;
  if (!inner || !viewport) throw new Error("Timeline not mounted after warm-up");
  let observations = 0;
  let maxGap = 0;
  let hidden = document.hidden;
  const onVisibility = () => { hidden ||= document.hidden; };
  document.addEventListener("visibilitychange", onVisibility);
  // Registered after useTailPin, like tail-pin.tsx. This samples the position
  // after resize handling, not an arbitrary point before layout in a frame.
  const observer = new ResizeObserver(() => {
    observations++;
    maxGap = Math.max(maxGap, viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop);
  });
  observer.observe(inner);
  performanceRecorder.sample(Date.now(), hidden);
  document.title = "replay-start";
  return {
    read() {
      const render = performanceRecorder.snapshot().pending.durations.liveRenderCommit;
      return {
        hidden, reducedMotion: matchMedia("(prefers-reduced-motion: reduce)").matches,
        resizeSamples: observations, maxResizeGap: maxGap,
        liveRenderCommits: render?.count ?? 0,
        liveRenderTotalMs: render && Math.round(render.totalMs * 10) / 10,
        liveRenderMaxMs: render && Math.round(render.maxMs * 10) / 10,
      };
    },
    dispose() {
      document.removeEventListener("visibilitychange", onVisibility);
      observer.disconnect();
    },
  };
}
