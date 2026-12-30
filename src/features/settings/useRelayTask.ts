import { useState } from "react";
import type { useAccessTask } from "./useWebAccessTask";

export type RelayTasks = ReturnType<typeof useAccessTask>;

// An explicit deployment may outlive the pane. A newer successful deployment
// or connection owns the fields even if the first result comes back last.
let nextRequest = 0;
let latestSuccess = 0;

export function reserveRelayResult() {
  const id = ++nextRequest;
  return function acceptResult() {
    latestSuccess = Math.max(latestSuccess, id);
    return () => id === latestSuccess;
  };
}

// Both cards live in the same pane. One lock covers both actions, while
// each card reports only the failure of its own last accepted action.
export function useRelayTask(shared: RelayTasks) {
  const [error, setError] = useState<string | null>(null);
  return {
    busy: shared.busy,
    mounted: shared.mounted,
    error,
    run: (action: () => Promise<void>) => shared.run(action, setError),
  };
}
