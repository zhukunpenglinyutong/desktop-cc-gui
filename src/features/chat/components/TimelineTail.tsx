import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { Message } from "@/lib/ipc";
import type { SessionState } from "../store";
import { AgentThinking } from "@/components/application/agent-thinking/agent-thinking";
import { RunActivityTrigger } from "./run-activity-panel";
import { modelDisplayName } from "@/features/chat/model-display-name";
import { ResponseCheckBadge } from "./response-check-badge";
import type { TFunction } from "i18next";
import { CompactionCurtain } from "./TimelineRowView";
import { formatUsage } from "./TimelineMessage";

type TailProps = {
  session: SessionState;
  items: readonly Message[];
  activeSessionKey: string | null;
  visible: boolean;
};

function useTailDetails({ session, items }: TailProps, t: TFunction) {
  const activeModel = useMemo(() => {
    if (session.activeModel) return session.activeModel;
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].model) return items[i].model;
    }
    return null;
  }, [session.activeModel, items]);

  const activeEffort = useMemo(() => {
    if (session.activeEffort) return session.activeEffort;
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].effort) return items[i].effort;
    }
    return null;
  }, [session.activeEffort, items]);

  const activeModelFormatted = useMemo(() => {
    return activeModel
      ? t("chat.metaModel", { model: modelDisplayName(activeModel) })
      : null;
  }, [activeModel, t]);

  const activeEffortFormatted = useMemo(() => {
    if (!activeEffort) return null;
    const key = `chat.effort${activeEffort.charAt(0).toUpperCase() + activeEffort.slice(1).toLowerCase()}`;
    const translated = t(key);
    const effortVal = translated && translated !== key ? translated : activeEffort;
    return t("chat.metaEffort", { effort: effortVal });
  }, [activeEffort, t]);

  // Tokens the reply in flight has spent, in the same "↑in ↓out" shape the
  // settled rows use. `turnUsage` is the run's reports summed (omp per
  // message, codex token_count); engines that report only at the end have
  // nothing until they do. Nothing is estimated from streamed text, so the
  // number is always real.
  const liveUsage = useMemo(
    () => formatUsage(session.turnUsage ?? session.usage),
    [session.turnUsage, session.usage],
  );
  return { activeModelFormatted, activeEffortFormatted, liveUsage };
}

// A host-sent compaction already shows in place (its /compact
// row became the grey line), so the tail only carries the
// engine's own mid-turn compaction — a flag with no row.
// That curtain stays inside the same trigger as the status
// line, so an open run-activity panel survives the switch
// and shows the compaction phase.
export function TimelineTail(props: TailProps) {
  const { t } = useTranslation();
  const { session, activeSessionKey, visible } = props;
  const { activeModelFormatted, activeEffortFormatted, liveUsage } = useTailDetails(props, t);
  if (session.compaction && !session.compaction.automatic) return null;
  return (
    <RunActivityTrigger
      sessionKey={activeSessionKey}
      className={session.compaction ? "ml-auto" : undefined}
    >
      {session.compaction ? (
        <CompactionCurtain />
      ) : (
        <AgentThinking
          variant="wave"
          label={t("chat.thinking")}
          className="py-2"
          paused={!visible}
          startedAt={session.turnStartedAt ?? undefined}
          durationFormatter={(d) => t("chat.metaDuration", { duration: d })}
          model={activeModelFormatted}
          effort={activeEffortFormatted}
          usage={liveUsage}
          metaExtra={<ResponseCheckBadge check={session.responseCheck} />}
          retry={
            session.retry
              ? session.retry.max > 0
                ? t("chat.retrying", {
                    attempt: session.retry.attempt,
                    max: session.retry.max,
                  })
                : t("chat.retryingNoMax", { attempt: session.retry.attempt })
              : null
          }
          retryDetail={session.retry?.message || null}
        />
      )}
    </RunActivityTrigger>
  );
}
