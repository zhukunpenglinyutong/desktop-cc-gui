// Run from the repository root. Keep generated HTML, original PNGs and fonts out of git.
import { copyFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const out = "artifacts/readme";
copyFileSync(join(process.argv[2], "templates/base.css"), join(out, "base.css"));
copyFileSync("public/app-icon.png", join(out, "icon.png"));
copyFileSync("node_modules/@fontsource-variable/inter/files/inter-latin-wght-normal.woff2", join(out, "inter.woff2"));

// Each slice lists the source in viewport pixels, then scale and position on the stage.
const pages = [
  {
    name: "01-hero", tint: "blue",
    zh: ["CC GUI", "一个窗口<br>多种编程引擎", "用 Claude Code 修复搜索，再用 Codex 补测试。侧栏按项目整理每段对话。"],
    en: ["CC GUI", "One window for<br>your coding CLIs", "Fix search with Claude Code and write tests with Codex. Pick up either conversation from the project sidebar."],
    crops: [
      ["engines", 0, 138, 308, 242, 1.12, -14, 36],
      ["engines", 700, 169, 254, 532, 1.06, 365, 58],
      ["engines", 377, 338, 318, 358, 0.92, 39, 325],
    ],
  },
  {
    name: "02-chat", tint: "sky",
    zh: ["对话 · 工具调用", "跟着对话<br>看改动", "AI 读了哪些文件，改了哪段代码？展开工具调用，查看命令和测试结果。"],
    en: ["Chat · Tool calls", "See what ran<br>and what passed", "Follow file edits in the conversation. Expand a command to check its arguments and read the test output."],
    crops: [
      ["review", 48, 71, 316, 244, 1.27, 4, 143],
      ["review", 97, 317, 342, 145, 1.26, 223, 370],
      ["review", 327, 9, 299, 40, 1.33, 222, 62],
    ],
  },
  {
    name: "03-git", tint: "green",
    zh: ["Git · 变更", "提交前<br>逐行检查", "逐行核对代码，把搜索修复和测试一起暂存。其他改动留到下次提交。"],
    en: ["Git · Changes", "Review each line<br>before you commit", "Check the diff, then stage the search fix and its tests together. Leave unrelated edits for another commit."],
    crops: [
      ["review", 636, 0, 400, 258, 1.02, 0, 32],
      ["review", 636, 513, 464, 268, 1, 181, 306],
    ],
  },
  {
    name: "04-plugins", tint: "violet",
    zh: ["插件市场", "看清权限<br>再装插件", "插件可以给会话起名、检查 React 代码。点开详情，先看看它需要哪些权限。"],
    en: ["Marketplace", "Check permissions<br>before installing", "Add automatic chat titles or a React code review panel. Open a plugin to see which permissions it requests."],
    crops: [
      ["plugins", 0, 0, 386, 359, 1.06, -25, 55],
      ["permissions", 750, 409, 262, 200, 1.11, 366, 289],
    ],
  },
];

for (const lang of ["en", "zh"]) {
  for (const { name, tint, crops, ...copy } of pages) {
    const [label, headline, lede] = copy[lang];
    const hero = name === "01-hero";
    const localized = lang === "en" && name === "02-chat"
      ? [...crops.slice(0, 2), ["review", 272, 9, 354, 40, 1.33, 149, 62]]
      : crops;
    const slices = localized.map(([shot, x, y, w, h, scale, left, top]) =>
      `<div class="crop ${shot}" style="--x:${x}px;--y:${y}px;--w:${w}px;--h:${h}px;--k:${scale};left:${left}px;top:${top}px"></div>`
    );
    const sources = theme => [...new Set(crops.map(([shot]) => shot))].map(shot =>
      `.${shot} { --shot: url(shots/${shot}-${lang}-${theme}.png) }`
    ).join("\n");
    writeFileSync(join(out, name + "-" + lang + ".html"), `<!doctype html>
<html lang="${lang === "zh" ? "zh-CN" : "en"}">
<meta charset="utf-8">
<link rel="stylesheet" href="base.css">
<style>
  @font-face { font-family: Inter; src: url(inter.woff2); font-weight: 100 900; }
  ${sources("light")}
  @media (prefers-color-scheme: dark) { ${sources("dark")} }
  .copy { gap: 24px; width: 386px; }
  .brand { display: flex; align-items: center; gap: 12px; font-size: 26px; font-weight: 700; letter-spacing: -1px; }
  .brand img { width: 60px; margin: -7px; }
  .eyebrow, .crop-label { font: 600 16px/1.4 var(--font-sans); }
  .headline { font-size: 49px; line-height: 1.22; letter-spacing: -.04em; }
  .headline.xl { font-size: 54px; }
  :lang(en) .headline { font-size: 40px; line-height: 1.12; }
  :lang(en) .headline.xl { font-size: 46px; }
  .lede { font-size: 20px; line-height: 1.65; text-wrap: balance; }
  .engines:first-child { transform: rotate(-2deg); }
  .engines:nth-child(2) { transform: rotate(2deg); }
  .engines:not(:first-child) { border-radius: 10px; }
  .chat-stage .review:first-child, .git-stage .review:first-child { transform: rotate(-1deg); }
  @media (prefers-color-scheme: dark) { .git-stage .review { filter: brightness(1.3); } }
  .crop-label { position: absolute; left: 366px; top: 237px; }
</style>
<div id="canvas" class="${hero ? "tall" : ""}" data-tint="${tint}">
  <div class="dots"></div>
  <div class="copy">
    ${hero ? `<span class="brand"><img src="icon.png">${label}</span>` : `<span class="eyebrow">${label}</span>`}
    <h2 class="headline ${hero ? "xl" : ""}">${headline}</h2>
    <p class="lede">${lede}</p>
  </div>
  <div class="stage ${name.slice(3)}-stage">
    ${slices.join("\n")}
    ${name === "04-plugins" ? '<span class="crop-label">React Doctor</span>' : ""}
  </div>
</div>
</html>`);
  }
}
