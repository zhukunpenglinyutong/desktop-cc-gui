import type { SessionMeta } from "./ipc";

/** The display fallback belongs to the current locale, never to the stored title. */
export function sessionTitle(
  session: Pick<SessionMeta, "customTitle" | "title">,
  fallback: string,
): string {
  return session.customTitle?.trim() || session.title?.trim() || fallback;
}
