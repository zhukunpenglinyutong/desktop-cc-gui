export function BreathingDot() {
  return (
    <span aria-hidden className="relative inline-flex size-2.5 shrink-0 items-center justify-center">
      <span className="absolute size-full rounded-full bg-[var(--color-status-streaming)] opacity-60 motion-safe:animate-ping" />
      <span className="relative size-1.5 rounded-full bg-[var(--color-status-streaming)]" />
    </span>
  );
}
