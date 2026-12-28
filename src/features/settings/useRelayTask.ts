import { useAccessTask } from "./useWebAccessTask";

export type RelayActions = {
  /** Deployment and connection share editable URL/key fields in the WAN pane. */
  relayTasks?: ReturnType<typeof useAccessTask>;
  saveRelayFields: (url: string, key: string, isCurrent?: () => boolean) => Promise<void>;
};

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

export function useRelayTask(shared: RelayActions["relayTasks"]) {
  const local = useAccessTask();

  function run(action: () => Promise<void>) {
    if (!shared) return local.run(action);
    return shared.run(() => local.run(action));
  }

  return { ...local, run, busy: shared?.busy ?? local.busy };
}
