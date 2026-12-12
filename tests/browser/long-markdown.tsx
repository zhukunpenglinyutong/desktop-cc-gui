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

async function appendPackets(
  packet: (i: number) => string,
  send: (suffix: string, final: boolean) => void,
  readSuffix: () => string | undefined,
  ready: () => boolean = () => true,
) {
  const interval = 20;
  let expected = "";
  const packets = Array.from({ length: 60 }, (_, i) => (expected += packet(i)));
  const boundaries = new Map(["", ...packets].map((text, i) => [text, i]));
  const delays: number[] = [];
  let sent = 0, liveMaxFrameMs = 0, prefixIntact = true;
  performanceRecorder.sample(Date.now(), document.hidden);
  const start = await frame();
  let last = start;
  function observe(now: number) {
    liveMaxFrameMs = Math.max(liveMaxFrameMs, now - last);
    last = now;
    const shown = readSuffix();
    const count = shown === undefined ? undefined : boundaries.get(shown);
    if (count === undefined || count < delays.length || count > sent) {
      prefixIntact = false;
      return;
    }
    while (delays.length < count) delays.push(now - (start + delays.length * interval));
  }
  // Keep absolute deadlines when a long commit makes several packets due.
  while (delays.length < packets.length || !ready()) {
    const due = Math.min(packets.length, 1 + Math.floor((last - start) / interval));
    if (due > sent) {
      sent = due;
      send(packets[sent - 1], sent === packets.length);
    }
    const now = await frame();
    observe(now);
    if (now - start > 10_000) throw new Error("Appended Markdown did not finish");
  }
  observe(await frame());
  const metrics = performanceRecorder.snapshot().pending.durations.liveRenderCommit;
  return {
    expected, packets: delays.length, prefixIntact, liveMaxFrameMs,
    scheduledToDomP95Ms: delays.sort((a, b) => a - b)[Math.ceil(delays.length * 0.95) - 1],
    liveRenderCommits: metrics?.count, liveRenderTotalMs: metrics?.totalMs,
  };
}

export async function runLongMarkdown(mode: string) {
  if (!/^(rich|code|grow)(50|100)$/.test(mode)) throw new Error("Unknown long Markdown case");
  const units = mode.endsWith("50") ? 50_000 : 100_000;
  const growing = mode.startsWith("grow");
  // Remove the closing fence while keeping the same starting source length.
  const { source, snippets, paragraphs } = documentFor(units + (growing ? 3 : 0), mode.startsWith("rich"));
  const initial = growing ? source.slice(0, -3) : source;
  const host = document.getElementById("fixture")!;
  const root = createRoot(host);
  const render = (suffix: string, streaming: boolean) => root.render(
    <div style={{ width: "100%", overflow: "auto" }}>
      <Markdown text={initial + suffix} workspacePath="" streaming={streaming} />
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
    if (growing) {
      const original = snippets[0];
      const read = () => codes.length === 1 ? codes[0].textContent : null;
      const start = await frame();
      render("", true);
      while (read() !== original) {
        if (await frame() - start > 10_000) throw new Error("Open code did not mount");
      }
      const openReadyMs = performance.now() - start;
      await frame();
      if (read() !== original) throw new Error("Open code changed before the first packet");
      const { expected, ...live } = await appendPackets(
        i => `// 追加${i} 👩‍💻 e\u0301\n`,
        suffix => render(suffix, true),
        () => {
          const code = read();
          return code?.startsWith(original) ? code.slice(original.length) : undefined;
        },
      );

      // Only close after packet 60 is visible, keeping final highlighting
      // out of the live append measurements.
      const whole = original + expected;
      const settleStart = await frame();
      let last = settleStart, settleMaxFrameMs = 0, codeIntact = read() === whole;
      render(expected + "```", false);
      do {
        const now = await frame();
        settleMaxFrameMs = Math.max(settleMaxFrameMs, now - last);
        last = now;
        if (read() !== whole) codeIntact = false;
        if (now - settleStart > 10_000) throw new Error("Closing highlight did not finish");
      } while (!ready());
      const settleReadyMs = last - settleStart;
      settleMaxFrameMs = Math.max(settleMaxFrameMs, (await frame()) - last);
      const complete = ready() && read() === whole &&
        codes[0].lastElementChild?.textContent === expected.trimEnd().split("\n").at(-1);
      return {
        status: !hidden && complete && codeIntact && live.prefixIntact && live.liveRenderCommits ? "PASS" : "FAIL",
        units, blocks: 1, hidden, codeIntact, complete, openReadyMs, ...live, settleReadyMs, settleMaxFrameMs,
      };
    }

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

    let codeIntact = true;
    function readSuffix() {
      if (codes.length !== snippets.length || codes[0] !== first || codes[codes.length - 1] !== final ||
        !highlighted(first) || !highlighted(final)) codeIntact = false;
      const end = host.querySelector(".prose-chat")?.lastElementChild;
      const tail = end?.classList.contains("md-chunk") ? end.lastElementChild : end;
      return tail?.tagName === "P" ? tail.textContent ?? "" : "";
    }
    const { expected, ...live } = await appendPackets(
      i => `追加${i}🙂。`,
      (suffix, final) => render("\n\n" + suffix, !final),
      readSuffix, ready,
    );
    const complete = matches(expected);
    return {
      status: !hidden && historyIntact && complete && live.prefixIntact && codeIntact && live.liveRenderCommits ? "PASS" : "FAIL",
      units, blocks: snippets.length, hidden, historyIntact, complete, codeIntact,
      historyFirstMs, historyReadyMs, historyMaxFrameMs, ...live,
    };
  } finally {
    document.removeEventListener("visibilitychange", onVisibility);
    root.unmount();
  }
}
