import type { SessionMeta } from "./ipc";

/** History replay supports zstd, while the session editor writes plain JSONL. */
export function isCompressedCodexSession(session: SessionMeta): boolean {
  const source = session.remote ? session.remotePath : session.filePath;
  return session.engine === "codex" && !!source?.endsWith(".jsonl.zst");
}
