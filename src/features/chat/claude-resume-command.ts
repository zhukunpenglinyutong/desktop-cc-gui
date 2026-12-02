const SESSION_UUID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i;

// Use the native ID to bypass Claude Code's interactive session picker.
export function claudeResumeCommand(engine: string, sessionId: string): string | null {
  if (engine !== "claude" || sessionId.length !== 36 || !SESSION_UUID.test(sessionId)) {
    return null;
  }
  return `claude --resume ${sessionId}`;
}
