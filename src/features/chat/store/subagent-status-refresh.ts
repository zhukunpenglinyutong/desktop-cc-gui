import { type Message, type SessionPage } from "@/lib/ipc";
import { sessionKey } from "./persistence";
import { patchSession } from "./stream";
import { deriveAgentTaskSteps } from "../components/agent-task-steps";
import type { SessionState } from "./stream";
import type { SessionDeps } from "./sessions";
import { freshStatusRows } from "./subagent-status-rows";

const SUBAGENT_STATUS_RETRY_DELAYS_MS = [2_000, 10_000, 30_000] as const;
const SUBAGENT_STATUS_PAGE_SIZE = 100;
/** After the backoff, keep polling at the capped interval for roughly ten
 *  minutes: a job whose completion never reaches the transcript (killed
 *  task, crashed engine) must not keep this tab reading forever. */
const SUBAGENT_STATUS_MAX_RETRIES = 20;
/** Only the pi-family extractor turns async completions into status rows. */
const SUBAGENT_STATUS_ENGINES: Record<string, true> = { pi: true, omp: true };
/** A hung read (remote / WSL page fetch) would otherwise hold `task.promise`
 *  forever and freeze every later refresh for this session. */
const SUBAGENT_STATUS_READ_TIMEOUT_MS = 60_000;

function withStatusReadTimeout<T>(read: Promise<T>, ms: number): Promise<T> {
  const { promise, resolve, reject } = Promise.withResolvers<T>();
  const timer = window.setTimeout(
    () => reject(new Error("subagent status read timed out")),
    ms,
  );
  read.then(
    (value) => {
      window.clearTimeout(timer);
      resolve(value);
    },
    (error) => {
      window.clearTimeout(timer);
      reject(error);
    },
  );
  return promise;
}

type StatusRefreshTask = {
  retriesScheduled: number;
  /** Retry attempts since the last `done` / `error` / tab revisit; unlike
   *  `retriesScheduled` this is not capped by the delay table. */
  retriesTotal: number;
  timer: number | null;
  promise: Promise<void> | null;
  cancelled: boolean;
  refreshAfterCancel: boolean;
  /** An arm that arrived while a cancelled read still held the slot; the
   *  backoff is re-scheduled once that read settles. */
  pendingArm: boolean;
};

function hasActiveSubagents(messages: Message[], engine: string): boolean {
  return deriveAgentTaskSteps(messages, false, engine).some(
    // `pending` covers a dispatch the current turn has not settled yet: its
    // display state may already be inferred as complete, but only a status
    // row can prove it.
    (step) => step.state === "active" || step.pending,
  );
}

function collectFresh(before: SessionState, page: SessionPage): Message[] {
  const pageRows = [...page.subagentHistory, ...page.messages];
  const currentRows = [...before.subagentHistory, ...before.messages];
  // Appended rows must sort after every transcript row on screen — the
  // folded history uses the same sequence space as `messages`.
  let firstSequence = 1;
  for (const message of [...currentRows, ...pageRows]) {
    if (message.seq >= firstSequence) firstSequence = message.seq + 1;
  }
  return freshStatusRows(currentRows, pageRows, firstSequence);
}

/** One refresh slot per open session. A cancelled read owns the slot until
 * it settles, including when the same native key is opened again. */
export class SubagentStatusRefresh {
  private readonly statusRefreshes = new Map<string, StatusRefreshTask>();

  constructor(private readonly deps: Pick<SessionDeps, "set" | "get" | "loadHistoryPage">) {}

  private createStatusTask(key: string): StatusRefreshTask {
    const task: StatusRefreshTask = {
      retriesScheduled: 0,
      retriesTotal: 0,
      timer: null,
      promise: null,
      cancelled: false,
      refreshAfterCancel: false,
      pendingArm: false,
    };
    this.statusRefreshes.set(key, task);
    return task;
  }

  readonly cancelStatusRefresh = (key: string) => {
    const task = this.statusRefreshes.get(key);
    if (!task) return;
    if (task.timer !== null) {
      window.clearTimeout(task.timer);
      task.timer = null;
    }
    task.cancelled = true;
    task.refreshAfterCancel = false;
    task.pendingArm = false;
    if (!task.promise) this.statusRefreshes.delete(key);
  };

  // The read in flight may finish after the window moved (a stream, a
  // reload, another history page); only fold it over the exact window it
  // was requested for. A cancelled task is left untouched: `clearRequest`
  // owns its restart (or the pending arm), so clearing its flag here would
  // drop the refresh that was queued for it.
  private stillFresh(key: string, task: StatusRefreshTask, before: SessionState, engine: string): boolean {
    const { get } = this.deps;
    if (this.statusRefreshes.get(key) !== task) return false;
    if (task.cancelled) return false;
    const store = get();
    const current = store.bySession[key];
    if (!current || current.streaming || store.streamingByKey[key]) {
      this.cancelStatusRefresh(key);
      return false;
    }
    if (
      !store.openTabs.some(
        (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
      )
    ) {
      this.cancelStatusRefresh(key);
      return false;
    }
    if (current.messages !== before.messages || current.subagentHistory !== before.subagentHistory) {
      if (hasActiveSubagents([...current.subagentHistory, ...current.messages], engine)) {
        this.scheduleStatusRetry(key, task, engine);
      } else {
        this.cancelStatusRefresh(key);
      }
      return false;
    }
    return true;
  }

  private async readStatus(key: string, task: StatusRefreshTask) {
    const { get, set, loadHistoryPage } = this.deps;
    const beforeStore = get();
    const tab = beforeStore.openTabs.find(
      (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
    );
    const before = beforeStore.bySession[key];
    if (
      !tab?.sessionId ||
      !before ||
      !SUBAGENT_STATUS_ENGINES[tab.engine] ||
      before.streaming ||
      beforeStore.streamingByKey[key] ||
      !hasActiveSubagents([...before.subagentHistory, ...before.messages], tab.engine)
    ) {
      this.cancelStatusRefresh(key);
      return;
    }

    const sessionId = tab.sessionId;
    const readPage = (beforeSeq: number | null) =>
      withStatusReadTimeout(
        loadHistoryPage(
          tab.engine,
          sessionId,
          tab.workspacePath,
          SUBAGENT_STATUS_PAGE_SIZE,
          beforeSeq,
        ),
        SUBAGENT_STATUS_READ_TIMEOUT_MS,
      );
    try {
      // `page.messages` carries the deliveries inside the newest window and
      // `page.subagentHistory` every one before it, so this single page is
      // the whole transcript's status. Paging older never adds a delivery.
      const page = await readPage(null);
      if (!this.stillFresh(key, task, before, tab.engine)) return;
      const rows = collectFresh(before, page);
      if (rows.length > 0) {
        patchSession(set, key, { messages: [...before.messages, ...rows] });
      }
      const current = get().bySession[key];
      if (
        current &&
        !current.streaming &&
        !get().streamingByKey[key] &&
        hasActiveSubagents([...current.subagentHistory, ...current.messages], tab.engine)
      ) {
        this.scheduleStatusRetry(key, task, tab.engine);
      } else {
        this.cancelStatusRefresh(key);
      }
    } catch {
      if (this.statusRefreshes.get(key) !== task || task.cancelled) return;
      const latestStore = get();
      const latest = latestStore.bySession[key];
      if (latest?.streaming || latestStore.streamingByKey[key]) {
        this.cancelStatusRefresh(key);
      } else if (
        latest &&
        hasActiveSubagents([...latest.subagentHistory, ...latest.messages], tab.engine)
      ) {
        this.scheduleStatusRetry(key, task, tab.engine);
      } else {
        this.cancelStatusRefresh(key);
      }
    }
  }

  private runStatusRefresh(key: string, task: StatusRefreshTask): Promise<void> {
    const { get } = this.deps;
    if (this.statusRefreshes.get(key) !== task || task.cancelled) return Promise.resolve();
    if (task.promise) return task.promise;

    const request = this.readStatus(key, task);
    task.promise = request;
    const clearRequest = () => {
      if (this.statusRefreshes.get(key) !== task || task.promise !== request) return;
      task.promise = null;
      if (task.refreshAfterCancel) {
        task.refreshAfterCancel = false;
        task.cancelled = false;
        task.retriesScheduled = 0;
        task.retriesTotal = 0;
        void this.runStatusRefresh(key, task);
      } else if (task.pendingArm) {
        // Manual reload finished while this read was in flight: restart the
        // backoff on the reloaded window instead of leaving the poll dead.
        task.pendingArm = false;
        task.cancelled = false;
        task.retriesScheduled = 0;
        task.retriesTotal = 0;
        const engine = get().openTabs.find(
          (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
        )?.engine;
        if (engine) this.scheduleStatusRetry(key, task, engine);
        else this.statusRefreshes.delete(key);
      } else if (task.cancelled || task.timer === null) {
        this.statusRefreshes.delete(key);
      }
    };
    void request.then(clearRequest, clearRequest);
    return request;
  }

  private scheduleStatusRetry(key: string, task: StatusRefreshTask, engine: string) {
    const { get } = this.deps;
    if (this.statusRefreshes.get(key) !== task || task.timer !== null) return;
    const latestStore = get();
    const latest = latestStore.bySession[key];
    if (
      !latest ||
      latest.streaming ||
      latestStore.streamingByKey[key] ||
      !latestStore.openTabs.some((tab) => sessionKey(tab.engine, tab.sessionId, tab.workspacePath) === key) ||
      !hasActiveSubagents([...latest.subagentHistory, ...latest.messages], engine)
    ) {
      this.cancelStatusRefresh(key);
      return;
    }
    // The transcript can settle after the engine's `done` event; keep polling
    // at the capped interval while the delegated task still appears active.
    if (task.retriesTotal >= SUBAGENT_STATUS_MAX_RETRIES) {
      this.cancelStatusRefresh(key);
      return;
    }
    task.retriesTotal += 1;
    const delayIndex = Math.min(
      task.retriesScheduled,
      SUBAGENT_STATUS_RETRY_DELAYS_MS.length - 1,
    );
    task.retriesScheduled = delayIndex + 1;
    const delay = SUBAGENT_STATUS_RETRY_DELAYS_MS[delayIndex];
    task.timer = window.setTimeout(() => {
      task.timer = null;
      void this.runStatusRefresh(key, task);
    }, delay);
  }

  readonly refreshSubagentStatus = (key: string): Promise<void> => {
    let task = this.statusRefreshes.get(key);
    if (task?.promise) {
      const activeTask = task;
      const inFlight = task.promise;
      if (!activeTask.cancelled) {
        // The turn just settled / failed: the read in flight still belongs to
        // the new signal, so restart the retry budget from here.
        activeTask.retriesScheduled = 0;
        activeTask.retriesTotal = 0;
        return inFlight;
      }
      activeTask.refreshAfterCancel = true;
      return inFlight.then(() => {
        if (this.statusRefreshes.get(key) === activeTask) return activeTask.promise ?? undefined;
      });
    }
    if (task?.timer !== null && task?.timer !== undefined) {
      window.clearTimeout(task.timer);
      task.timer = null;
    }
    task ??= this.createStatusTask(key);
    task.cancelled = false;
    // A fresh signal (turn settled, failure, tab revisit) re-arms the budget.
    task.retriesScheduled = 0;
    task.retriesTotal = 0;
    return this.runStatusRefresh(key, task);
  };

  /** The page just loaded is already the newest page, so reading it again
   *  right away can only return the same rows. When it still shows a running
   *  subagent, wait out the first backoff instead. */
  readonly armStatusRetry = (key: string): void => {
    const { get } = this.deps;
    const store = get();
    const tab = store.openTabs.find(
      (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
    );
    const session = store.bySession[key];
    if (
      !tab ||
      !session ||
      !SUBAGENT_STATUS_ENGINES[tab.engine] ||
      session.streaming ||
      store.streamingByKey[key] ||
      !hasActiveSubagents([...session.subagentHistory, ...session.messages], tab.engine)
    ) {
      return;
    }
    let task = this.statusRefreshes.get(key);
    if (task?.timer !== null && task?.timer !== undefined) return;
    if (task?.promise) {
      // A cancelled read (manual reload took over) still holds the slot; arm
      // once it settles instead of dropping the backoff for good.
      if (task.cancelled) task.pendingArm = true;
      return;
    }
    task ??= this.createStatusTask(key);
    task.cancelled = false;
    task.refreshAfterCancel = false;
    task.retriesScheduled = 0;
    task.retriesTotal = 0;
    this.scheduleStatusRetry(key, task, tab.engine);
  };
}
