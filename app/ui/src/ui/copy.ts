import { focusOn } from "./focus.ts";

/** Copies a text and tells whether it worked. */
export async function copyText(text: string): Promise<boolean> {
  // Browsers have no clipboard for pages without HTTPS, which is how most open this one.
  if (navigator.clipboard) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // The old way may still be allowed.
    }
  }
  const before = document.activeElement;
  const area = document.createElement("textarea");
  area.value = text;
  area.className = "unseen";
  // Beside an open dialog nothing can be selected.
  (before?.closest("dialog") ?? document.body).append(area);
  area.select();
  const copied = document.execCommand("copy");
  area.remove();
  focusOn(before);
  return copied;
}
