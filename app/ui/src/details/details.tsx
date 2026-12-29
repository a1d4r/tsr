import type { JSX } from "@solidjs/web";
import { t } from "./text.ts";

export function Details(props: { hash: string }): JSX.Element {
  return (
    <h1>
      {t().title} {props.hash}
    </h1>
  );
}
