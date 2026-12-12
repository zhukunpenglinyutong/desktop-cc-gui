// Build only the replay page, with the application's production Vite settings.
// Keep this separate from dist so it cannot be packaged into the desktop app.
import { build, preview } from "vite";

const page = "tests/browser/chat-stress.html";
const outDir = "node_modules/.cache/ccgui-chat-stress";
await build({
  build: { outDir, rollupOptions: { input: page } },
  publicDir: false,
});
const server = await preview({
  build: { outDir },
  preview: { host: "127.0.0.1", port: 4173, strictPort: true },
});
console.log(`Open ${server.resolvedUrls.local[0]}${page} and keep that tab in front. Reload for another sample.`);
