import type { JSX } from "@solidjs/web";
import { createSignal } from "solid-js";
import { Button } from "../ui/button.tsx";
import { copyText } from "../ui/copy.ts";
import { t } from "./text.ts";

const SHOWN_MS = 2500;

/** Answers on itself, for a notice would be under a dialog. */
export function CopyButton(props: { text: string; children: string }): JSX.Element {
  const [answer, setAnswer] = createSignal<"copied" | "notCopied" | undefined>();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const copy = async (): Promise<void> => {
    const copied = await copyText(props.text);
    clearTimeout(timer);
    setAnswer(copied ? "copied" : "notCopied");
    timer = setTimeout(() => setAnswer(undefined), SHOWN_MS);
  };
  const label = (): string => {
    const now = answer();
    return now ? t()[now] : props.children;
  };
  return (
    <Button icon={answer() === "copied" ? "check" : "copy"} onClick={() => void copy()}>
      <span aria-live="polite">{label()}</span>
    </Button>
  );
}
