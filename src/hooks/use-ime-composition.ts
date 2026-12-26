import { useCallback, useRef } from "react";

/** WebKit can deliver the confirming key after compositionend with only code 229. */
export function isImeKey(event: KeyboardEvent): boolean {
  return event.isComposing || event.keyCode === 229;
}

/** Track composition synchronously even when a keydown omits both IME flags. */
export function useImeComposition() {
  const composing = useRef(false);
  const reset = useCallback(() => {
    composing.current = false;
  }, []);
  const ownsKey = useCallback(
    (event: KeyboardEvent) => composing.current || isImeKey(event),
    [],
  );
  return {
    ownsKey,
    reset,
    inputProps: {
      onCompositionStart: () => {
        composing.current = true;
      },
      onCompositionEnd: reset,
      onBlur: reset,
    },
  };
}
