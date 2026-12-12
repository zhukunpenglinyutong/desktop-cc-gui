// Build only the replay page, with the application's production Vite settings.
// Keep this separate from dist so it cannot be packaged into the desktop app.
import { build, preview } from "vite";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const page = "tests/browser/chat-stress.html";
const buildReplay = (outDir) => build({
  build: { outDir, rollupOptions: { input: page } },
  publicDir: false,
});

if (process.argv[2] === "--native") {
  const modes = process.argv.slice(3);
  if (!modes.length) modes.push("plain", "formatted", "rich");
  const supported = ["plain", "formatted", "rich", "rich50", "rich100", "code50", "code100", "grow50", "grow100"];
  if (modes.some(mode => !supported.includes(mode))) {
    throw new Error(`Use pnpm bench:chat:native [${supported.join("|")}] ...`);
  }
  const outDir = mkdtempSync(join(tmpdir(), "ccgui-chat-replay-"));
  try {
    await buildReplay(outDir);
    // A fresh isolated WebView for each sample. Use the project's locked
    // runtime without launching the desktop app or a loopback server.
    for (const mode of modes) {
      execFileSync("cargo", [
        "run", "--locked", "--manifest-path", "src-tauri/Cargo.toml",
        "--example", "chat_replay", "--", outDir, mode,
      ], { stdio: "inherit" });
    }
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
} else {
  const outDir = "node_modules/.cache/ccgui-chat-stress";
  await buildReplay(outDir);
  const server = await preview({
    build: { outDir },
    preview: { host: "127.0.0.1", port: 4173, strictPort: true },
  });
  console.log(`Open ${server.resolvedUrls.local[0]}${page} and keep that tab in front. Reload for another sample.`);
}
