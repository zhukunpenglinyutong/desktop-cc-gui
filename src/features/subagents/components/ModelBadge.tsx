export function ModelBadge({ model }: { model: string }) {
  return (
    <span
      title={model}
      className="min-w-0 truncate rounded-md border border-separator-border bg-background-secondary-default px-1.5 py-0.5 text-caption-2-medium leading-4 text-text-secondary"
    >
      {model}
    </span>
  );
}
