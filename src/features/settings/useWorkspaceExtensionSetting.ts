import { useEffect, useState } from "react";
import { ipc, type PiTrustTarget, type Workspace } from "@/lib/ipc";

type Target = "omp" | Pick<Workspace, "id" | "path">;

function readSetting(target: Target) {
  return target === "omp"
    ? ipc.getOmpWorkspaceExtensions()
    : ipc.getPiWorkspaceTrust(target.id, target.path);
}

/** A Pi target is scoped to one menu selection. Never apply a late result to
 * the next selection, even if the two workspaces share a path. */
export function useWorkspaceExtensionSetting(target: Target | null) {
  const [state, setState] = useState<{
    target: Target;
    value: boolean | null;
    saving: boolean;
    failed: boolean;
    changedTarget?: PiTrustTarget;
  }>();
  const current = state?.target === target ? state : undefined;

  useEffect(() => {
    if (target === null) return;
    let active = true;
    void readSetting(target).catch(() => null).then((value) => {
      if (active) setState({ target, value, saving: false, failed: false });
    });
    return () => { active = false; };
  }, [target]);

  const save = async (next: boolean, expected?: PiTrustTarget) => {
    if (!current || current.value === null || current.saving) return false;
    const { target } = current;
    setState({ ...current, saving: true, failed: false });
    const write = target === "omp"
      ? ipc.setOmpWorkspaceExtensions(next)
      : next
        ? ipc.setPiWorkspaceTrust(target.id, target.path, true, expected)
        : ipc.setPiWorkspaceTrust(target.id, target.path, false);
    // A rejected reply can follow a commit. Only a read can resolve that
    // ambiguity. If it also fails, block changes until the next load.
    let changedTarget: PiTrustTarget | undefined;
    const value = await write.catch((error) => {
      if ((error instanceof Error ? error.message : error) === "PI_WORKSPACE_CHANGED") {
        changedTarget = expected;
        return false;
      }
      return readSetting(target);
    }).catch(() => null);
    setState((previous) => previous?.target === target
      ? { target, value, saving: false, failed: !changedTarget && value !== null && value !== next, changedTarget }
      : previous);
    return value === next;
  };

  return { value: current?.value, saving: current?.saving, failed: current?.failed, changedTarget: current?.changedTarget, save };
}
