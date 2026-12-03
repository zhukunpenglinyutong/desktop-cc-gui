const SESSION_UUID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i;

// Use the native ID to bypass Claude Code's interactive session picker.
// No `cd`: path quoting differs per shell, and a workspace name must never reach the command.
export function claudeResumeCommand(engine: string, sessionId: string): string | null {
  if (engine !== "claude" || !SESSION_UUID.test(sessionId)) {
    return null;
  }
  return `claude --resume ${sessionId}`;
}
