// Local CPU microbenchmark. No DOM, IPC, model, or real-time frame scheduling.
import { performance } from "node:perf_hooks";
import { StreamReveal } from "../src/features/chat/components/stream-reveal.ts";
import { clock } from "../tests/helpers/reveal-clock.ts";

const updates = 200;
console.log(`Node ${process.version} / ${process.platform}-${process.arch}, median of 9 runs, ${updates} appends per run`);
for (const length of [1_000, 10_000, 100_000]) {
  // Materialize the same snapshots for all runs, outside the measured loop.
  const base = "汉".repeat(length);
  const snapshots = Array.from({ length: updates }, (_, i) => base + "字".repeat(i + 1));
  for (const text of snapshots) text.charCodeAt(text.length - 1);
  function run() {
    const c = clock(), controller = new StreamReveal(false, c.api);
    controller.update(base, true);
    const start = performance.now();
    for (const text of snapshots) controller.update(text, true);
    const elapsed = performance.now() - start;
    controller.finish();
    if (controller.read(0, Infinity) !== length + updates || c.pending()) throw Error("incomplete reveal");
    return elapsed;
  }
  run();
  run();
  const timings = Array.from({ length: 9 }, run).sort((a, b) => a - b);
  console.log(`${length} UTF-16 units: ${timings[4].toFixed(3)} ms`);
}
