import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/base/buttons/button";
import { Input } from "@/components/base/input/input";

/** Shared by the sidebar and workspace settings. Only new groups commit on blur. */
export function GroupNameEditor({
  renameFrom,
  submitLabel,
  onCommit,
  onCancel,
}: {
  renameFrom?: string;
  submitLabel?: string;
  /** Returns a localized validation error, or null when the name was accepted. */
  onCommit: (name: string) => string | null;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const creating = renameFrom === undefined;
  const [value, setValue] = useState(renameFrom ?? "");
  const [hint, setHint] = useState<string | null>(null);
  // A key or button action can be followed by blur before React removes the field.
  const finished = useRef(false);
  function commit() {
    if (finished.current) return;
    finished.current = true;
    const error = onCommit(value);
    if (error) {
      finished.current = false;
      setHint(error);
    }
  }
  function cancel() {
    if (finished.current) return;
    finished.current = true;
    onCancel();
  }

  return (
    <>
      <Input
        autoFocus
        size="small"
        className="min-w-0 flex-1"
        placeholder={creating ? t("settings.newGroupPlaceholder") : undefined}
        aria-label={creating ? undefined : t("settings.renameGroup")}
        isInvalid={Boolean(hint)}
        hint={hint ?? undefined}
        value={value}
        onChange={(v) => {
          setValue(v);
          if (hint) setHint(null);
        }}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
          if (e.key === "Enter") {
            e.preventDefault();
            commit();
          } else if (e.key === "Escape") {
            e.preventDefault();
            cancel();
          }
        }}
        onBlur={() => {
          if (creating && value.trim()) commit();
          else cancel();
        }}
      />
      {submitLabel && (
        <Button
          variant="primary"
          size="small"
          className="shrink-0"
          disabled={!value.trim()}
          onPointerDown={(e) => e.preventDefault()}
          onClick={commit}
        >
          {submitLabel}
        </Button>
      )}
    </>
  );
}
