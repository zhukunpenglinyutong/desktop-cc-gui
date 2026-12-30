import type { Message } from "@/lib/ipc";

type Fields = Record<string, unknown>;

function fields(value: unknown): Fields | undefined {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Fields : undefined;
}

/** Only the receipt identifies successful writes. An empty list suppresses
 * proposed paths. Undefined leaves ordinary tool formats untouched. */
export function codexPatchPaths(message: Message): string[] | undefined {
  if (message.text !== "apply_patch") return;
  if (parentId(message)) {
    return fields(message.result)?.status === "completed" ? undefined : [];
  }
  let output = message.result;
  if (typeof message.args !== "string") {
    if (typeof fields(message.args)?.input !== "string") return;
    if (typeof output !== "string" && !fields(output)?.metadata) return;
  }
  if (typeof output === "string" && output.trimStart().startsWith("{")) {
    try {
      output = JSON.parse(output);
    } catch {
      return []; // Incomplete receipt.
    }
  }
  const envelope = fields(output);
  if (envelope) {
    if (fields(envelope.metadata)?.exit_code !== 0 || envelope.isError || envelope.success === false) return [];
    output = envelope.output;
  }
  if (typeof output !== "string") return [];
  const [header, ...lines] = output.split(/\r?\n/);
  if (header !== "Success. Updated the following files:") return [];
  return lines.flatMap(line => {
    const match = /^[AMD] (.+)$/.exec(line);
    return match ? [match[1]] : [];
  });
}

type FileEvent = Pick<Message, "text" | "result" | "runId"> & { role?: string; toolCallId?: string | null };

function parentId(event: FileEvent): string | undefined {
  if ((event.role && event.role !== "tool") || event.text !== "apply_patch") return;
  // codex_app::handle_file_change emits one stable child id per file.
  return /^codex:file:(.+):\d+$/.exec(event.toolCallId ?? "")?.[1];
}

/** The native transcript has one row per patch. Fold per-file receipts into
 * that row, retaining raw input, original seq and any authoritative output. */
function withReceipts(parent: Message, updates: FileEvent[]): Message {
  // An item_completed FileChange from disk is authoritative, even when
  // declined or empty. A late stream receipt must not revive a rejected edit.
  if (fields(parent.result)?.status != null) return parent;
  const prior = fields(fields(parent.result)?.details)?.perFileResults;
  const files = new Map<string, Fields>();
  if (parent.result != null) {
    if (!Array.isArray(prior)) return parent;
    for (const value of prior) {
      const file = fields(value);
      if (typeof file?.toolCallId !== "string") return parent;
      files.set(file.toolCallId, file);
    }
  }
  const count = files.size;
  for (const update of updates) {
    const id = update.toolCallId;
    const result = fields(update.result);
    if (!id || !result || files.has(id)) continue;
    const { details, ...status } = result;
    const confirmed = status.status === "completed" && !status.isError;
    files.set(id, { ...status, ...(confirmed ? fields(details) : { isError: true }), toolCallId: id });
  }
  if (count === files.size) return parent;
  return { ...parent, result: { ...fields(parent.result), details: { perFileResults: [...files.values()] } } };
}

/** Works both ways around the first-page race, including observers that only
 * receive the final receipt. A different turn or ambiguous ID cannot own it. */
export function joinCodexPatches<T extends FileEvent>(
  history: Message[],
  incoming: T[],
  samePrompt?: (saved: Message, incoming: T) => boolean,
  runId?: string,
) {
  if (!incoming.some(parentId)) return null;
  const parents = new Map<string, number>();
  let prompt: Message | undefined;
  for (let i = history.length - 1; i >= 0; i--) {
    const row = history[i];
    if (row.role === "user") {
      prompt = row;
      break;
    }
    if (row.role !== "tool" || !row.toolCallId ||
        (row.text !== "apply_patch" && row.text !== "exec_command")) continue;
    parents.set(row.toolCallId, parents.has(row.toolCallId) ? -1 : i);
  }
  const groups = new Map<number, T[]>();
  let seenPrompt = false;
  let sameTurn = true;
  const remaining = incoming.filter(event => {
    if (event.role === "user") {
      sameTurn = !seenPrompt && !!prompt && !!samePrompt?.(prompt, event);
      seenPrompt = true;
    }
    if (!sameTurn) return true;
    const id = parentId(event);
    const index = id ? parents.get(id) : undefined;
    if (index === undefined || index < 0) return true;
    const owner = history[index].runId;
    const incomingRun = runId ?? event.runId;
    if (owner && incomingRun && owner !== incomingRun) return true;
    const group = groups.get(index);
    if (group) group.push(event);
    else groups.set(index, [event]);
    return false;
  });
  if (!groups.size) return null;
  let messages = history;
  const matched = new Set<Message>();
  for (const [index, group] of groups) {
    // A transcript can end after the exec_command request, before the
    // structured FileChange. Its live child ID identifies the patch.
    const saved = history[index];
    const patch = saved.text === "exec_command" ? {
      ...saved,
      text: "apply_patch",
      result: saved.result == null ? saved.result : { output: saved.result, details: { perFileResults: [] } },
    } : saved;
    const owner = runId ?? group.find(event => event.runId)?.runId;
    const row = withReceipts(owner && !patch.runId ? { ...patch, runId: owner } : patch, group);
    if (row !== history[index]) {
      if (messages === history) messages = history.slice();
      messages[index] = row;
    }
    matched.add(row);
  }
  return { messages, remaining, matched };
}
