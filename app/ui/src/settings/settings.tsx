import type { JSX } from "@solidjs/web";
import { t } from "./text.ts";

export function Settings(): JSX.Element {
  return <h1>{t().title}</h1>;
}
