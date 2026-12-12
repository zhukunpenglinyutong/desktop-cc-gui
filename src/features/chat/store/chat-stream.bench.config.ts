import { defineConfig } from "vitest/config";
import base from "../../../../vitest.config";

// Opt in to the large synthetic histories without running them in pnpm test.
export default defineConfig({
  ...base,
  test: { ...base.test, include: ["src/features/chat/store/chat-stream.bench.ts"] },
});
