/** The six effort stops, in slider order (Codex Astra catalog order). */
export const EFFORT_LEVELS = [
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
  "ultra",
] as const;

export type RegularEffortLevel = (typeof EFFORT_LEVELS)[number];
export type EffortLevel = RegularEffortLevel | "persistent";

export type PersistentAvailability = "hidden" | "unavailable" | "available";

export function persistentAvailability(
  engineId: string,
  modelId: string,
  supportsPersistent?: boolean,
): PersistentAvailability {
  if (engineId !== "codex") return "hidden";
  if (supportsPersistent) return "available";
  return modelId === "gpt-6.3-astra" ? "unavailable" : "hidden";
}

/** i18n label key per effort stop. */
export const EFFORT_LABEL_KEYS: Record<EffortLevel, string> = {
  low: "chat.effortLow",
  medium: "chat.effortMedium",
  high: "chat.effortHigh",
  xhigh: "chat.effortXhigh",
  max: "chat.effortMax",
  ultra: "chat.effortUltra",
  persistent: "chat.effortPersistent",
};

/** Engines known to support reasoning effort configuration (all supported engines). */
export const EFFORT_SUPPORTED_ENGINES: Record<string, true> = {
  claude: true,
  codex: true,
  omp: true,
  pi: true,
  agy: true,
  qoder: true,
  "qoder-cn": true,
  grok: true,
  opencode: true,
  kimi: true,
  dsh: true,
  minimax: true,
  codebuddy: true,
};

export function supportsEffort(
  engineId: string,
  engines?: { id: string; supportsEffort?: boolean }[],
): boolean {
  const found = engines?.find((e) => e.id === engineId);
  if (found && typeof found.supportsEffort === "boolean") {
    return found.supportsEffort;
  }
  return Boolean(EFFORT_SUPPORTED_ENGINES[engineId] ?? true);
}
