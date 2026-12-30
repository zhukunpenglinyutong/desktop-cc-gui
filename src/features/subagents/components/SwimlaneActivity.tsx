import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { AgentActivityStep } from "@/features/chat/components/agent-task-steps";
import { RunToolGroup, type InspectorTool } from "./RunToolGroup";

type ActivityGroup =
  | { kind: "message"; key: string; step: AgentActivityStep }
  | { kind: "tools"; key: string; command: boolean; tools: InspectorTool[] };

function groupActivity(activity: AgentActivityStep[]): ActivityGroup[] {
  const groups: ActivityGroup[] = [];
  for (const [index, step] of activity.entries()) {
    const key = String(index);
    if (!step.tool) {
      groups.push({ kind: "message", key, step });
      continue;
    }
    const command = Boolean(step.command);
    const tool = { ...step, key };
    const previous = groups.at(-1);
    if (previous?.kind === "tools" && previous.command === command) {
      previous.tools.push(tool);
    } else {
      groups.push({ kind: "tools", key, command, tools: [tool] });
    }
  }
  return groups;
}

export function SwimlaneActivity({ activity }: { activity: AgentActivityStep[] }) {
  const { t } = useTranslation();
  const groups = useMemo(() => groupActivity(activity), [activity]);
  return (
    <ol className="space-y-2.5" data-testid="swimlane-agent-steps">
      {groups.map((group) => (
        <li key={group.key}>
          {group.kind === "tools" ? <RunToolGroup tools={group.tools} label={group.command ? t("subagents.commandGroup") : undefined} /> : (
            <div className="space-y-0.5 px-1 text-body-2-regular whitespace-pre-wrap text-text-primary [overflow-wrap:anywhere] select-text">
              <p>{group.step.label}</p>
              {group.step.status && <p className="text-caption-1-regular text-text-tertiary">{group.step.status}</p>}
            </div>
          )}
        </li>
      ))}
    </ol>
  );
}
