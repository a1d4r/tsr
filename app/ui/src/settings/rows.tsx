import type { JSX } from "@solidjs/web";
import { createSignal, createUniqueId, flush, Show } from "solid-js";
import type { Mode, SettingKey } from "../types.ts";
import { IconButton } from "../ui/button.tsx";
import { Choices, NumberField, Slider, TextArea, TextField } from "../ui/field.tsx";
import { focusable } from "../ui/focus.ts";
import { Icon } from "../ui/icons.tsx";
import type { Form } from "./form.ts";
import { errors } from "./form.ts";
import { placeOf, sizes } from "./scale.ts";
import { t } from "./text.ts";

type NumberKey =
  | "cache"
  | "read_ahead"
  | "seconds_ahead"
  | "seconds_behind"
  | "preload"
  | "connections"
  | "disconnect_timeout"
  | "download_limit"
  | "upload_limit";
type SwitchKey = "no_auth" | "by_time" | "dht" | "pex" | "utp";
type ModeKey = "encryption" | "ipv6";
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

const switches = () => [
  { value: false, label: t().off },
  { value: true, label: t().on },
];
const modes = (): ReadonlyArray<{ value: Mode; label: string }> => [
  { value: "off", label: t().off },
  { value: "auto", label: t().auto },
  { value: "on", label: t().on },
];

const unitOf = (name: SettingKey): string | undefined =>
  ({
    cache: t().mib,
    read_ahead: "%",
    seconds_ahead: t().seconds,
    seconds_behind: t().seconds,
    preload: t().mib,
    disconnect_timeout: t().seconds,
    download_limit: t().kib,
    upload_limit: t().kib,
  })[String(name)];

function defaultText(form: Form, name: SettingKey): string {
  if (name === "preload") {
    return t().half;
  }
  const value = form.defaultOf(name);
  if (name === "encryption" || name === "ipv6") {
    return modes().find((mode) => mode.value === value)?.label ?? "";
  }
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

type LineProps = {
  label: string;
  /** Shown when asked for. */
  hint?: string;
  error?: string;
  /** It was set at the start. */
  fixed?: boolean;
  edited?: boolean;
  /** On a phone what it holds goes under the label. */
  long?: boolean;
  /** What the button that takes it back says, if there is anything to take back. */
  reset?: string;
  onReset?: () => void;
  children: JSX.Element;
};

export function Line(props: LineProps): JSX.Element {
  const [hinted, setHinted] = createSignal(false);
  const id = createUniqueId();
  let line: HTMLDivElement | undefined;
  const reset = (): void => {
    // The button goes away. Only keys need the focus back: on a phone it would open the keyboard.
    const byKeys = document.activeElement?.matches(":focus-visible");
    props.onReset?.();
    flush();
    if (byKeys && line) {
      focusable(line.querySelector(".field") ?? line)[0]?.focus();
    }
  };
  return (
    <div ref={line} class={["setting", { long: props.long, edited: props.edited }]} role="group" aria-label={props.label}>
      <div class="name">
        <span>{props.label}</span>
        <Show when={props.hint}>
          <button
            type="button"
            class="button quiet square"
            aria-label={t().explain(props.label)}
            aria-expanded={hinted() ? "true" : "false"}
            aria-controls={id}
            onClick={() => setHinted(!hinted())}
          >
            <Icon name={props.fixed ? "lock" : "info"} />
          </button>
        </Show>
      </div>
      {props.children}
      <Show when={props.reset}>
        {(label) => (
          <div class="reset">
            <IconButton icon="reset" label={label()} onClick={reset} />
          </div>
        )}
      </Show>
      <p id={id} class="hint note" hidden={!hinted()}>
        {props.hint}
      </p>
      <Show when={props.error}>
        <p class="wrong note bad" role="alert">
          {props.error}
        </p>
      </Show>
    </div>
  );
}

/** A setting, and the way back to its default. */
function Row(props: {
  form: Form;
  name: SettingKey;
  label: string;
  hint: string;
  long?: boolean;
  onReset?: () => void;
  children: JSX.Element;
}): JSX.Element {
  const setting = () => props.form.document().settings[props.name];
  const edit = () => props.form.edits()[props.name];
  const canReset = () => !isLocked(props.form, props.name) && (edit() === undefined ? setting().source === "file" : edit() !== null);
  const origin = (): string =>
    setting().source === "flag" ? t().byFlag(`--${props.name.replaceAll("_", "-")}`) : t().byVariable(`TSR_${props.name.toUpperCase()}`);
  return (
    <Line
      label={props.label}
      hint={isFixed(props.form, props.name) ? `${origin()} ${props.hint}` : props.hint}
      error={errors()[props.name]}
      fixed={isFixed(props.form, props.name)}
      edited={edit() !== undefined}
      long={props.long}
      reset={canReset() ? t().resetTo(defaultText(props.form, props.name)) : undefined}
      onReset={() => {
        props.form.change(props.name, null);
        props.onReset?.();
      }}
    >
      {props.children}
    </Line>
  );
}

const SHARES = Array.from({ length: 20 }, (_, at) => (at + 1) * 5);
const SECONDS_AHEAD = [10, 15, 20, 30, 45, 60, 90, 120, 180, 240, 300, 420, 600];
const SECONDS_BEHIND = [0, 5, 10, ...SECONDS_AHEAD.slice(1)];

// Where it is not known how much memory there is; more can still be typed.
const ENOUGH_MEMORY = 4096;

/** What the slider of a setting goes over, if it has one. */
function sizesOf(form: Form, name: NumberKey): Array<number> | undefined {
  if (name === "seconds_ahead") {
    return SECONDS_AHEAD;
  }
  if (name === "seconds_behind") {
    return SECONDS_BEHIND;
  }
  if (name === "cache") {
    // By time it is only a bound.
    return form.now("by_time") ? undefined : sizes(64, form.document().memory ?? ENOUGH_MEMORY);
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
  const label = (): string => (props.name === "cache" && props.form.now("by_time") ? t().most : t()[props.name]);
  const hint = (): string => {
    if (props.name === "cache" && props.form.now("by_time")) {
      return t().mostHint;
    }
    if (props.name !== "read_ahead") {
      return t()[`${props.name}Hint`];
    }
    const all = props.form.now("cache");
    const ahead = Math.round((all * Math.min(props.form.now("read_ahead"), 100)) / 100);
    return t().read_aheadHint(ahead, all - ahead);
  };
  return (
    <Row form={props.form} name={props.name} label={label()} hint={hint()} onReset={() => setEmptied(false)}>
      <NumberField
        bare
        slider={
          <Show when={sizesOf(props.form, props.name)}>
            {(all) => (
              <Slider
                label={label()}
                last={all().length - 1}
                value={placeOf(props.form.now(props.name) ?? 0, all())}
                text={`${props.form.now(props.name)} ${unitOf(props.name)}`}
                disabled={isLocked(props.form, props.name)}
                onValue={(at) => change(all()[at] ?? null)}
              />
            )}
          </Show>
        }
        label={label()}
        disabled={isLocked(props.form, props.name)}
        unit={unitOf(props.name)}
        placeholder={props.form.defaultOf(props.name)?.toString() ?? "∞"}
        value={value()}
        onValue={change}
      />
    </Row>
  );
}

export function SwitchRow(props: { form: Form; name: SwitchKey }): JSX.Element {
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]} hint={t()[`${props.name}Hint`]}>
      <div class="field">
        <Choices
          label={t()[props.name]}
          options={switches()}
          value={props.form.now(props.name)}
          disabled={isLocked(props.form, props.name)}
          onValue={(value) => props.form.change(props.name, value)}
        />
      </div>
    </Row>
  );
}

export function ModeRow(props: { form: Form; name: ModeKey }): JSX.Element {
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]} hint={t()[`${props.name}Hint`]}>
      <div class="field">
        <Choices
          label={t()[props.name]}
          options={modes()}
          value={props.form.now(props.name)}
          disabled={isLocked(props.form, props.name)}
          onValue={(value) => props.form.change(props.name, value)}
        />
      </div>
    </Row>
  );
}

const EXAMPLES: Partial<Record<TextKey, string>> = {
  s3_endpoint: "https://",
  s3_region: "us-east-1",
  listen_tls: "0.0.0.0:8443",
};

export function TextRow(props: { form: Form; name: TextKey }): JSX.Element {
  const [emptied, setEmptied] = createSignal(false);
  const value = (): string => {
    const now = props.form.now(props.name);
    return emptied() && now === props.form.defaultOf(props.name) ? "" : (now ?? "");
  };
  return (
    <Row form={props.form} name={props.name} label={t()[props.name]} hint={t()[`${props.name}Hint`]} long onReset={() => setEmptied(false)}>
      <TextField
        bare
        label={t()[props.name]}
        disabled={isLocked(props.form, props.name)}
        placeholder={props.form.defaultOf(props.name) ?? EXAMPLES[props.name]}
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
    <Row form={props.form} name={props.name} label={t()[props.name]} hint={t()[`${props.name}Hint`]} long>
      <TextField
        bare
        label={t()[props.name]}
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

const partsOf = (text: string, end: RegExp): Array<string> =>
  text
    .split(end)
    .map((part) => part.trim())
    .filter(Boolean);

/** A list as a text. As typed: the setting itself has no empty parts, and the next one starts empty. */
function createList(form: Form, name: "hosts" | "trackers", end: RegExp, joint: string) {
  const [typed, setTyped] = createSignal("");
  const value = (): string => {
    const now = (form.now(name) ?? []).join(joint);
    return partsOf(typed(), end).join(joint) === now ? typed() : now;
  };
  const change = (next: string): void => {
    setTyped(next);
    form.change(name, partsOf(next, end));
  };
  return { value, change };
}

export function HostsRow(props: { form: Form }): JSX.Element {
  const list = createList(props.form, "hosts", /[\s,]+/, ", ");
  return (
    <Row form={props.form} name="hosts" label={t().hosts} hint={t().hostsHint} long>
      <TextField
        bare
        label={t().hosts}
        placeholder="tsr.example.com"
        disabled={isLocked(props.form, "hosts")}
        value={list.value()}
        onValue={list.change}
      />
    </Row>
  );
}

export function TrackersRow(props: { form: Form }): JSX.Element {
  const list = createList(props.form, "trackers", /\n/, "\n");
  const own = (): boolean => props.form.now("trackers") !== null;
  return (
    <>
      <Row form={props.form} name="trackers" label={t().ownTrackers} hint={t().ownTrackersHint}>
        <div class="field">
          <Choices
            label={t().ownTrackers}
            options={switches()}
            value={own()}
            disabled={isLocked(props.form, "trackers")}
            onValue={(on) => props.form.change("trackers", on ? (props.form.saved("trackers") ?? []) : null)}
          />
        </div>
      </Row>
      <Show when={own()}>
        <TextArea
          bare
          label={t().trackers}
          hint={t().trackersHint}
          disabled={isLocked(props.form, "trackers")}
          rows={6}
          value={list.value()}
          onValue={list.change}
        />
      </Show>
    </>
  );
}
