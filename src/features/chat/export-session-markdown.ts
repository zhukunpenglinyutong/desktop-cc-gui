import i18n from "@/lib/i18n";
import { errorText } from "@/lib/errors";
import { ipc } from "@/lib/ipc";
import { isWeb } from "@/lib/platform";
import {
  formatConversationMarkdown,
  markdownFilename,
  markdownTitle,
  markdownTurn,
  type MarkdownSession,
  type MarkdownTurn,
} from "./export-markdown";
import { loadHistoryPage, useChatStore } from "./store";

const PAGE_SIZE = 100;
const MAX_EXPORT_BYTES = 32 * 1024 * 1024;

export async function exportSessionMarkdown(session: MarkdownSession): Promise<void> {
  if (isWeb) return;
  const { t } = i18n;
  let token: string | null = null;
  try {
    const untitled = t("chat.exportMarkdownUntitled");
    const { workspacePath, engine, sessionId, remotePath } = session;
    const remote = session.remote && remotePath ? { workspacePath, engine, sessionId, remotePath } : undefined;
    token = await ipc.beginMarkdownExport(
      t("chat.exportMarkdown"),
      markdownFilename(markdownTitle(session, untitled), untitled),
      remote,
    );
    if (!token) return;

    const encoder = new TextEncoder();
    const pages: MarkdownTurn[][] = [];
    let bodyBytes = 0;
    let before: number | null | undefined;
    for (;;) {
      const page = remote
        ? await ipc.loadRemoteMarkdownPage(token, before)
        : await loadHistoryPage(engine, sessionId, workspacePath, PAGE_SIZE, before, session);
      const turns: MarkdownTurn[] = [];
      for (const message of page.messages) {
        const turn = markdownTurn(message);
        if (!turn) continue;
        bodyBytes += encoder.encode(turn.text).length;
        if (bodyBytes > MAX_EXPORT_BYTES) throw new Error(t("chat.exportMarkdownTooLarge"));
        turns.push(turn);
      }
      pages.push(turns);
      if (page.nextBefore === null) break;
      if (!Number.isSafeInteger(page.nextBefore) || (before != null && page.nextBefore >= before)) {
        throw new Error(t("chat.exportMarkdownHistoryFailed"));
      }
      before = page.nextBefore;
    }
    const content = formatConversationMarkdown(session, pages.reverse().flat(), {
      untitled,
      engine: t("chat.exportMarkdownEngine"),
      workspace: t("chat.exportMarkdownWorkspace"),
      timestamp: t("chat.exportMarkdownTimestamp"),
      user: t("chat.exportMarkdownUser"),
      assistant: t("chat.exportMarkdownAssistant"),
      images: (count) => t("chat.exportMarkdownImages", { count }),
    });
    if (encoder.encode(content).length > MAX_EXPORT_BYTES) throw new Error(t("chat.exportMarkdownTooLarge"));
    await ipc.exportMarkdownFile(token, content);
    token = null;
  } catch (error) {
    useChatStore.setState({ actionError: t("chat.exportMarkdownFailed", { error: errorText(error) }) });
  } finally {
    // If preparing the export failed, release its destination and snapshot.
    // The backend also expires abandoned tokens if the window went away.
    if (token) void ipc.discardMarkdownExport(token).catch(() => {});
  }
}
