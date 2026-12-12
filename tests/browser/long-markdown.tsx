import { createRoot } from "react-dom/client";
import Markdown from "@/features/chat/components/Markdown";
import { performanceRecorder } from "@/lib/performance-diagnostics";

// Give every fence a highlighted final token. Plain code or a partially
// highlighted first batch must not count as a completed historical reply.
function documentFor(units: number, rich: boolean) {
  const paragraphs: string[] = [];
  const snippets: string[] = [];
  const line = (id: number) => `const label${id}: string = "中文 👩‍💻 e\u0301";\n`;
  const fence = (code: string) => {
    snippets.push(code);
    return "```ts\n" + code + "```";
  };
  let source = "";
  if (rich) {
    for (let i = 1; i <= units / 400; i++) {
      const end = `\n\n| 批次 | 状态 |\n| --- | --- |\n| ${i} | 完成 |\n\n` + fence(line(i) + `// 第 ${i} 批\n`);
      const intro = `第 ${i} 段 👩‍💻 e\u0301 `.padEnd(400 - end.length - (i === 1 ? 0 : 2), "字");
      paragraphs.push(intro);
      source += (i === 1 ? "" : "\n\n") + intro + end;
    }
  } else {
    let code = "";
    for (let i = 1; code.length + line(i).length + 12 <= units; i++) code += line(i);
    source = fence((code + "//").padEnd(units - 10, "字") + "\n");
  }
  if (source.length !== units) throw new Error("Incorrect fixture length");
  return { source, snippets, paragraphs };
}

const frame = () => new Promise<number>(resolve => requestAnimationFrame(() => resolve(performance.now())));

export async function runLongMarkdown(mode: string) {
  if (!/^(rich|code)(50|100)$/.test(mode)) throw new Error("Unknown long Markdown case");
  const units = mode.endsWith("50") ? 50_000 : 100_000;
  const { source, snippets, paragraphs } = documentFor(units, mode.startsWith("rich"));
  const host = document.getElementById("fixture")!;
  const root = createRoot(host);
  const render = (suffix: string, streaming: boolean) => root.render(
    <div style={{ width: "100%", overflow: "auto" }}>
      <Markdown text={source + suffix} workspacePath="" streaming={streaming} />
    </div>,
  );
  const codes = host.getElementsByTagName("code");
  const ready = () => codes.length === snippets.length &&
    Array.from(codes).every(code => code.lastElementChild?.classList.contains("hljs-comment")) &&
    !host.querySelector('[aria-busy="true"]');

  // Read the full document only after each timed phase.
  function matches(tail: string) {
    const ps = host.getElementsByTagName("p");
    const tables = host.getElementsByTagName("table");
    return ready() && snippets.every((code, i) => codes[i].textContent === code) &&
      ps.length === paragraphs.length + (tail ? 1 : 0) &&
      (!tail || ps[ps.length - 1].textContent === tail) &&
      tables.length === paragraphs.length && paragraphs.every((text, i) => {
        const cells = tables[i].querySelectorAll("th, td");
        return ps[i].textContent === text && cells.length === 4 &&
          cells[0].textContent === "批次" && cells[1].textContent === "状态" &&
          cells[2].textContent === String(i + 1) && cells[3].textContent === "完成";
      });
  }

  let hidden = document.hidden;
  const onVisibility = () => { hidden ||= document.hidden; };
  document.addEventListener("visibilitychange", onVisibility);
  try {
    const start = await frame();
    let last = start, historyFirstMs: number | undefined, historyMaxFrameMs = 0;
    render("", false);
    while (!ready()) {
      const now = await frame();
      historyMaxFrameMs = Math.max(historyMaxFrameMs, now - last);
      last = now;
      if (host.querySelector(".prose-chat")?.firstChild) historyFirstMs ??= now - start;
      if (now - start > 10_000) throw new Error("Historical Markdown did not finish");
    }
    const historyReadyMs = last - start;
    historyMaxFrameMs = Math.max(historyMaxFrameMs, (await frame()) - last);
    const historyIntact = historyFirstMs !== undefined && matches("");
    const first = codes[0], final = codes[codes.length - 1];
    const highlighted = (code: Element) => code.lastElementChild?.classList.contains("hljs-comment");

    const interval = 20;
    let expected = "";
    const packets = Array.from({ length: 60 }, (_, i) => (expected += `追加${i}🙂。`));
    const boundaries = new Map(["", ...packets].map((text, i) => [text, i]));
    const delays: number[] = [];
    let sent = 0, liveMaxFrameMs = 0;
    let prefixIntact = true, codeIntact = true;
    function observe(now: number) {
      liveMaxFrameMs = Math.max(liveMaxFrameMs, now - last);
      last = now;
      if (codes.length !== snippets.length || codes[0] !== first || codes[codes.length - 1] !== final ||
        !highlighted(first) || !highlighted(final)) codeIntact = false;
      const end = host.querySelector(".prose-chat")?.lastElementChild;
      const tail = end?.classList.contains("md-chunk") ? end.lastElementChild : end;
      const shown = tail?.tagName === "P" ? tail.textContent ?? "" : "";
      const count = boundaries.get(shown);
      if (count === undefined || count < delays.length || count > sent) {
        prefixIntact = false;
        return;
      }
      while (delays.length < count) delays.push(now - (liveStart + delays.length * interval));
    }
    performanceRecorder.sample(Date.now(), hidden);
    const liveStart = await frame();
    last = liveStart;
    // Keep absolute deadlines if a long commit causes several packets to
    // arrive together. The final packet settles the reply without a throttle.
    while (delays.length < packets.length || !ready()) {
      const due = Math.min(packets.length, 1 + Math.floor((last - liveStart) / interval));
      if (due > sent) {
        sent = due;
        render("\n\n" + packets[sent - 1], sent < packets.length);
      }
      const now = await frame();
      observe(now);
      if (now - liveStart > 10_000) throw new Error("Appended Markdown did not finish");
    }
    observe(await frame());
    const metrics = performanceRecorder.snapshot().pending.durations.liveRenderCommit;
    const complete = matches(expected);
    return {
      status: !hidden && historyIntact && complete && prefixIntact && codeIntact && metrics?.count ? "PASS" : "FAIL",
      units, blocks: snippets.length, packets: delays.length, hidden, historyIntact, complete, prefixIntact, codeIntact,
      historyFirstMs, historyReadyMs, historyMaxFrameMs, liveMaxFrameMs,
      scheduledToDomP95Ms: delays.sort((a, b) => a - b)[Math.ceil(delays.length * 0.95) - 1],
      liveRenderCommits: metrics?.count, liveRenderTotalMs: metrics?.totalMs,
    };
  } finally {
    document.removeEventListener("visibilitychange", onVisibility);
    root.unmount();
  }
}
