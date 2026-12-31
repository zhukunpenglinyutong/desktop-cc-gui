import { edgeBand } from "@/features/chat/split/tree";
import type { FileSide } from "./file-store-types";

/** Files sit beside the entire conversation layout, not inside one session
 * pane. Hit-test the visible element so an overlay cannot receive a drop
 * through its background. The composer owns its own, more specific target. */
export function createFileSplitDrop() {
  let area: HTMLElement | null = null;
  function clear() {
    area?.removeAttribute("data-file-drop");
    area = null;
  }
  function update(hit: Element | null, x: number): FileSide | null {
    const next = hit?.closest<HTMLElement>("[data-file-split-area]") ?? null;
    if (next !== area) clear();
    if (!next) return null;
    const { left, width } = next.getBoundingClientRect();
    const offset = x - left;
    const band = edgeBand(width);
    if (width < 2 || offset < 0 || offset > width || Math.min(offset, width - offset) > band) {
      clear();
      return null;
    }
    const side = offset < width / 2 ? "left" : "right";
    area = next;
    if (area.dataset.fileDrop !== side) area.dataset.fileDrop = side;
    return side;
  }
  return { clear, update };
}
