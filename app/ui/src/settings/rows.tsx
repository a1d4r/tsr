import type { JSX } from "@solidjs/web";
import { createSignal, flush, Show } from "solid-js";
import type { SettingKey } from "../types.ts";
import { Button } from "../ui/button.tsx";
import { NumberField, Slider, Switch, TextArea, TextField } from "../ui/field.tsx";
import { focusable } from "../ui/focus.ts";
import { Icon } from "../ui/icons.tsx";
import type { Form } from "./form.ts";
import { errors } from "./form.ts";
import { placeOf, sizes } from "./scale.ts";
import { t } from "./text.ts";

type NumberKey = "cache" | "read_ahead" | "preload" | "connections" | "disconnect_timeout" | "download_limit" | "upload_limit";
type SwitchKey = "no_auth" | "dht" | "pex" | "utp" | "force_encryption";
type TextKey =
  | "listen"
  | "listen_tls"
  | "cert"
  | "key"
  | "downloads"
  | "s3_endpoint"
  | "s3_bucket"
  | "s3_region"
  | "s3_prefix"
  | "s3_access_key";
type HiddenKey = "auth" | "s3_secret_key";
type ListKey = "hosts" | "trackers";

const unitOf = (name: SettingKey): string | undefined =>
  ({ cache: t().mib, read_ahead: "%", preload: t().mib, disconnect_timeout: t().seconds, download_limit: t().kib, upload_limit: t().kib })[
    String(name)
  ];

function defaultText(form: Form, name: SettingKey): string {
  if (name === "preload") {
    return t().half;
  }
  const value = form.defaultOf(name);
  if (value === null) {
    return { trackers: t().builtIn, download_limit: t().unlimited, upload_limit: t().unlimited }[String(name)] ?? t().unset;
  }
  if (typeof value === "boolean") {
    return value ? t().on : t().off;
  }
  if (Array.isArray(value)) {
    return value.join(", ") || t().nothing;
  }
  return [value, unitOf(name)].filter(Boolean).join(" ");
}

const isFixed = (form: Form, name: SettingKey): boolean => ["flag", "env"].includes(form.document().settings[name].source);

const isLocked = (form: Form, name: SettingKey): boolean => !form.document().writable || isFixed(form, name);

/** What is known of a setting, and the way back to its default. */
function Row(props: {
  form: Form;
  name: SettingKey;
  label: string;
  wide?: boolean;
  onReset?: () => void;
  children: JSX.Element;
}): JSX.Element {
  let row: HTMLDivElement | undefined;
  const setting = () => props.form.document().settings[props.name];
  const edit = () => props.form.edits()[props.name];
  const canReset = () => !isLocked(props.form, props.name) && (edit() === undefined ? setting().source === "file" : edit() !== null);
  const origin = (): string =>
    setting().source === "flag" ? t().byFlag(`--${props.name.replaceAll("_", "-")}`) : t().byVariable(`TSR_${props.name.toUpperCase()}`);
  const reset = (): void => {
    // The button goes away. Only keys need the focus back: on a phone it would open the keyboard.
    const byKeys = document.activeElement?.matches(":focus-visible");
    props.form.change(props.name, null);
    props.onReset?.();
    flush();
    if (byKeys && row) {
      focusable(row)[0]?.focus();
    }
  };
  return (
    <div ref={row} class={["setting", { wide: props.wide, edited: edit() !== undefined }]} role="group" aria-label={props.label}>
      {props.children}
      <div class="facts note">
        <Show when={edit() !== undefined}>
          <strong>{t().unsaved}</strong>
        </Show>
        <span>{t().byDefault(defaultText(props.form, props.name))}</span>
        <Show when={!setting().live}>
          <span class="tag">{t().afterRestart}</span>
        </Show>
        <Show when={isFixed(props.form, props.name)}>
          <span class="origin">
            <Icon name="lock" />
            {origin()}
          </span>
        </Show>
        <Show when={canReset()}>
          <Button kind="quiet" onClick={reset}>
            {t().reset}
          </Button>
        </Show>
      </div>
    </div>
  );
}

const SHARES = Array.from({ length: 20 }, (_, at) => (at + 1) * 5);

// Where it is not known how much memory there is; more can still be typed.
const ENOUGH_MEMORY = 4096;

/** What the slider of a setting goes over, if it has one. */
function sizesOf(form: Form, name: NumberKey): Array<number> | undefined {
  if (name === "cache") {
    return sizes(64, form.document().memory ?? ENOUGH_MEMORY);
  }
  if (name === "read_ahead") {
    return SHARES;
  }
  return name === "preload" ? sizes(0, form.now("cache")) : undefined;
}

export function NumberRow(props: { form: Form; name: NumberKey }): JSX.Element {
  // An emptied field means the default, but showing it at once would get in the way of typing.
  const [emptied, setEmptied] = createSignal(false);
  const value = (): number | null => {
    const now = props.form.now(props.name);
    return emptied() && now === props.form.defaultOf(props.name) ? null : now;
  };
  const change = (next: number | null): void => {
    setEmptied(next === null);
    const most = props.name === "preload" ? props.form.now("cache") : Infinity;
    props.form.change(props.name, next === null ? null : Math.min(next, most));
  };
  const hint = (): string => {
    if (props.name !== "read_ahead") {
      return t()[`${props.name}Hint`];
    }
    const all = props.form.now("cache");
    const ahead = Math.round((all * Math.min(props.form.now("read_ahead"), 100)) / 100);
    return t().read_aheadHint(ahead, all - ahead);
  };
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]} onReset={() => setEmptied(false)}>
      <NumberField
        slider={
          <Show when={sizesOf(props.form, props.name)}>
            {(all) => (
              <Slider
                label={t()[props.name]}
                last={all().length - 1}
                value={placeOf(props.form.now(props.name) ?? 0, all())}
                text={`${props.form.now(props.name)} ${unitOf(props.name)}`}
                disabled={isLocked(props.form, props.name)}
                onValue={(at) => change(all()[at] ?? null)}
              />
            )}
          </Show>
        }
        label={t()[props.name]}
        hint={hint()}
        error={errors()[props.name]}
        disabled={isLocked(props.form, props.name)}
        unit={unitOf(props.name)}
        placeholder={props.form.defaultOf(props.name)?.toString()}
        value={value()}
        onValue={change}
      />
    </Row>
  );
}

export function SwitchRow(props: { form: Form; name: SwitchKey }): JSX.Element {
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]}>
      <Switch
        label={t()[props.name]}
        hint={t()[`${props.name}Hint`]}
        checked={props.form.now(props.name)}
        disabled={isLocked(props.form, props.name)}
        onChange={(checked) => props.form.change(props.name, checked)}
      />
      <Show when={errors()[props.name]}>
        <p class="note bad" role="alert">
          {errors()[props.name]}
        </p>
      </Show>
    </Row>
  );
}

export function TextRow(props: { form: Form; name: TextKey }): JSX.Element {
  const [emptied, setEmptied] = createSignal(false);
  const value = (): string => {
    const now = props.form.now(props.name);
    return emptied() && now === props.form.defaultOf(props.name) ? "" : (now ?? "");
  };
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]} onReset={() => setEmptied(false)}>
      <TextField
        label={t()[props.name]}
        hint={t()[`${props.name}Hint`]}
        error={errors()[props.name]}
        disabled={isLocked(props.form, props.name)}
        placeholder={props.form.defaultOf(props.name) ?? undefined}
        value={value()}
        onValue={(next) => {
          setEmptied(next === "");
          props.form.change(props.name, next.trim() || null);
        }}
      />
    </Row>
  );
}

// What the server says instead of a password.
const HIDDEN = "***";

export function HiddenRow(props: { form: Form; name: HiddenKey }): JSX.Element {
  const isHidden = (): boolean => props.form.now(props.name) === HIDDEN;
  const kept = (): string => (isLocked(props.form, props.name) ? t().authSet : t()[`${props.name}Kept`]);
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]}>
      <TextField
        label={t()[props.name]}
        hint={t()[`${props.name}Hint`]}
        error={errors()[props.name]}
        disabled={isLocked(props.form, props.name)}
        placeholder={isHidden() ? kept() : t()[`${props.name}Example`]}
        value={isHidden() ? "" : (props.form.now(props.name) ?? "")}
        onValue={(next) => {
          // Emptied after a change of mind, the field keeps the password there was.
          props.form.change(props.name, next || (props.form.saved(props.name) === HIDDEN ? HIDDEN : null));
        }}
      />
    </Row>
  );
}

const linesOf = (text: string): Array<string> =>
  text
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);

function ListField(props: { form: Form; name: ListKey }): JSX.Element {
  // As typed: the setting itself has no empty lines, and the next one starts empty.
  const [typed, setTyped] = createSignal("");
  const value = (): string => {
    const now = (props.form.now(props.name) ?? []).join("\n");
    return linesOf(typed()).join("\n") === now ? typed() : now;
  };
  return (
    <TextArea
      label={t()[props.name]}
      hint={t()[`${props.name}Hint`]}
      error={errors()[props.name]}
      disabled={isLocked(props.form, props.name)}
      rows={props.name === "trackers" ? 6 : 2}
      value={value()}
      onValue={(next) => {
        setTyped(next);
        props.form.change(props.name, linesOf(next));
      }}
    />
  );
}

export function HostsRow(props: { form: Form }): JSX.Element {
  return (
    <Row form={props.form} name="hosts" label={t().hosts}>
      <ListField form={props.form} name="hosts" />
    </Row>
  );
}

export function TrackersRow(props: { form: Form }): JSX.Element {
  const own = (): boolean => props.form.now("trackers") !== null;
  return (
    <Row form={props.form} name="trackers" label={t().ownTrackers} wide>
      <Switch
        label={t().ownTrackers}
        hint={t().ownTrackersHint}
        checked={own()}
        disabled={isLocked(props.form, "trackers")}
        onChange={(checked) => props.form.change("trackers", checked ? (props.form.saved("trackers") ?? []) : null)}
      />
      <Show when={own()}>
        <ListField form={props.form} name="trackers" />
      </Show>
    </Row>
  );
}
