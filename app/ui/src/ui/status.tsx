import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { Button } from "./button.tsx";
import type { IconName } from "./icons.tsx";
import { Icon } from "./icons.tsx";
import { t } from "./text.ts";

/** What to show where there is nothing yet; children say or do what comes next. */
export function Empty(props: { icon?: IconName; title: string; children?: JSX.Element }): JSX.Element {
  return (
    <div class="empty">
      <Show when={props.icon}>{(name) => <Icon name={name()} />}</Show>
      <h2>{props.title}</h2>
      {props.children}
    </div>
  );
}

export function Spinner(props: { label?: string }): JSX.Element {
  return (
    <div class="spinner" role="status">
      <span class="ring" />
      {props.label ?? t().loading}
    </div>
  );
}

/** A share from 0 to 1. */
export function Progress(props: { value: number; label: string }): JSX.Element {
  const share = (): number => Math.min(100, Math.max(0, Math.round(props.value * 100)));
  return (
    <div class="progress" role="progressbar" aria-label={props.label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={share()}>
      <span style={{ width: `${share()}%` }} />
    </div>
  );
}

/** Nothing for an empty text. */
export function ErrorNote(props: { text: string; onRetry?: () => void }): JSX.Element {
  return (
    <Show when={props.text}>
      <div class="error" role="alert">
        <Icon name="alert" />
        <span>{props.text}</span>
        <Show when={props.onRetry}>
          <Button kind="quiet" onClick={() => props.onRetry?.()}>
            {t().retry}
          </Button>
        </Show>
      </div>
    </Show>
  );
}
