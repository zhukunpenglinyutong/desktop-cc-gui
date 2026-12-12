import "../../src/index.css";
import "@/lib/i18n";

const params = new URLSearchParams(location.search);
const mode = ["rich50", "rich100", "code50", "code100", "grow50", "grow100"].find(name => params.has(name));

// Load only one fixture. The document benchmark should not allocate the ten
// session histories, and the timeline replay should retain its lazy renderer.
if (params.has("resources") && !params.has("native")) {
  // closeTab persists the remaining tab list. The synthetic store must
  // neither read nor overwrite the developer's restored tabs on this origin.
  Object.defineProperty(window, "localStorage", {
    configurable: true,
    value: { getItem: () => null, setItem() {}, removeItem() {} },
  });
  const output = document.querySelector("output")!;
  void import("./chat-resources").then(({ runResources }) => runResources(output)).catch(error => {
    output.textContent = JSON.stringify({ status: "ERROR", error: String(error) });
    output.dataset.phase = "error";
  });
} else if (mode) {
  const output = document.querySelector("output")!;
  const native = params.has("native");
  void import("./long-markdown").then(async ({ runLongMarkdown }) => {
    output.textContent = "Running…";
    // A new WebView may still be hidden when its modules finish loading.
    // Warm up the window like the timeline replay, before mounting Markdown.
    for (let i = 0; i < 10; i++) await new Promise(requestAnimationFrame);
    if (native) document.title = "replay-start";
    output.textContent = JSON.stringify(await runLongMarkdown(mode));
  }).catch(error => {
    output.textContent = JSON.stringify({ status: "ERROR", error: String(error) });
  }).finally(() => {
    if (native) document.title = "replay-end:" + output.textContent;
  });
} else {
  void import("./chat-stress");
}
