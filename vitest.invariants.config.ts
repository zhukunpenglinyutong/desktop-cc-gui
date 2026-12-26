import { existsSync } from "node:fs";
import { defineConfig } from "vitest/config";
import base from "./vitest.config";

// Keep these explicit. A renamed regression must not silently fall out of PR checks.
const include = [
  "src/components/application/ai-chat/create-root-cache-store.test.ts",
  "src/components/application/ai-chat/slash-command-menu.test.tsx",
  "src/features/bots/bot-avatar-view.test.tsx",
  "src/features/chat/active-monitor.test.ts",
  "src/features/chat/active-monitor.test.tsx",
  "src/features/chat/background-followup.test.ts",
  "src/features/chat/codex-settle.test.ts",
  "src/features/chat/components/ConversationFooter.test.tsx",
  "src/features/chat/components/ConversationToc.test.tsx",
  "src/features/chat/components/Markdown.test.tsx",
  "src/features/chat/components/MessageImages.test.tsx",
  "src/features/chat/components/MessageTimeline.test.tsx",
  "src/features/chat/components/ProcessDisclosure.test.tsx",
  "src/features/chat/components/RunStatusStrip.test.tsx",
  "src/features/chat/components/edit-line-stats.test.ts",
  "src/features/chat/components/long-fence.test.ts",
  "src/features/chat/components/math-delimiters.test.ts",
  "src/features/chat/components/resolve-fork-anchor.test.ts",
  "src/features/chat/components/run-activity-panel.test.tsx",
  "src/features/chat/components/session-history-selectors.test.tsx",
  "src/features/chat/components/text-reference.acceptance.test.tsx",
  "src/features/chat/components/timeline-rows.test.ts",
  "src/features/chat/components/use-composer-images.test.tsx",
  "src/features/chat/components/use-scroll-follow.test.ts",
  "src/features/chat/components/use-tail-pin.test.tsx",
  "src/features/chat/composer-image-scope.test.tsx",
  "src/features/chat/internal-rows.test.ts",
  "src/features/chat/launch-model.test.ts",
  "src/features/chat/normalized-runtime-events.test.ts",
  "src/features/chat/observer-streaming.test.ts",
  "src/features/chat/question.test.tsx",
  "src/features/chat/queue-drain.test.ts",
  "src/features/chat/session-model-memory.test.ts",
  "src/features/chat/session-timeline-keepalive.test.tsx",
  "src/features/chat/split/SplitLayout.test.tsx",
  "src/features/chat/split/store.test.ts",
  "src/features/chat/store.test.ts",
  "src/features/chat/store/attachments.test.ts",
  "src/features/chat/store/composer-attachments.test.ts",
  "src/features/chat/store/engine-events.lifecycle.test.ts",
  "src/features/chat/store/engine-events.notifications.test.ts",
  "src/features/chat/store/stream.test.ts",
  "src/features/chat/store/subagent-status.test.ts",
  "src/features/chat/store/tabs.test.ts",
  "src/features/chat/store/tool-batching.test.ts",
  "src/features/chat/usage-accounting.test.ts",
  "src/features/chat/usage-refresh-after-turn.test.ts",
  "src/features/chat/use-chat-sidebar.test.tsx",
  "src/features/files/usePreviewScrollMemory.test.tsx",
  "src/features/plugins/manager/usePlugins.test.ts",
  "src/features/plugins/runtime/loader.test.ts",
  "src/hooks/use-throttled.test.tsx",
  "src/lib/remote-wire.test.ts",
  "src/lib/transport-previous-loopback.test.ts",
  "src/lib/transport-remote.test.ts",
];

for (const file of include) {
  if (!existsSync(new URL(file, import.meta.url))) throw new Error(`Missing invariant suite: ${file}`);
}

export default defineConfig({
  ...base,
  test: { ...base.test, include },
});
