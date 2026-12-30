import { useEffect, useMemo, useState } from "react";
import type { BackgroundTaskItem } from "@/features/chat/components/agent-task-steps";
import { commandOutput } from "@/features/chat/components/agent-task-steps/shell-commands";
import { loadHistoryPage, type ActiveSession } from "@/features/chat/store";
import i18n from "@/lib/i18n";

type HistoryOutput = { output?: string; stderr?: string; error?: string };

/** Only a compact history row needs a second read. Never replace a live log
 * or a different drawer's preview with a late IPC response. */
export function useTaskHistoryOutput(
  { engine, sessionId, workspacePath }: ActiveSession,
  task: BackgroundTaskItem | undefined,
): HistoryOutput {
  const { outputTruncated, output } = task ?? {};
  const { seq, toolCallId } = task?.outputSource ?? task ?? {};
  const request = useMemo(
    () => outputTruncated && sessionId && seq !== undefined && toolCallId
      ? { engine, sessionId, workspacePath, seq, toolCallId }
      : undefined,
    [engine, sessionId, workspacePath, seq, toolCallId, outputTruncated],
  );
  const [loaded, setLoaded] = useState<{ request: typeof request; value: HistoryOutput }>();

  useEffect(() => {
    if (!request) return;
    let cancelled = false;
    const { engine, sessionId, workspacePath, seq, toolCallId } = request;
    // beforeSeq is exclusive. The page may also contain hidden status rows.
    void loadHistoryPage(engine, sessionId, workspacePath, 1, seq + 1).then(
      (page) => {
        if (cancelled) return;
        const row = page.messages.find((row) =>
          row.seq === seq && row.role === "tool" && row.toolCallId === toolCallId);
        const full = row && commandOutput(row.result);
        setLoaded({ request, value: full?.output === undefined && full?.stderr === undefined
          ? { error: i18n.t("common.error") } : full });
      },
      (error: unknown) => {
        if (!cancelled) setLoaded({ request, value: { error: String(error) } });
      },
    );
    return () => { cancelled = true; };
  }, [request]);

  if (outputTruncated && !request) return { output, error: i18n.t("common.error") };
  return request && loaded?.request === request ? { output, ...loaded.value } : { output };
}
