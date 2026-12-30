import { createSignal } from "solid-js";
import type { SettingKey, SettingsChange, SettingsDocument, SettingSource } from "../types.ts";
import type { Mistakes, Read } from "./rules.ts";

export type Form = {
  document: () => SettingsDocument;
  /** What is in force. */
  saved: Read;
  /** The same with the edits. */
  now: Read;
  defaultOf: Read;
  /** The edits as they are to be sent. */
  edits: () => SettingsChange;
  /** What a restart returns a setting to if it was changed only until then; else what is in force. */
  configOf: Read;
  /** Whether a setting was changed, or will be once the edits are saved, only until a restart. */
  isPassing: (key: SettingKey) => boolean;
  /** What an edit makes of a setting; `null` is the default, `undefined` what a restart would make of it. */
  change: <K extends SettingKey>(key: K, value: SettingsChange[K]) => void;
};

// Outlive the page: a look at the torrents must not lose them.
const [edits, setEdits] = createSignal<SettingsChange>({});
export const [errors, setErrors] = createSignal<Mistakes>({});
export { edits };

export function discard(): void {
  setEdits({});
  setErrors({});
}

/** Forgets the edits that were sent, but not those made meanwhile. */
export function settle(sent: SettingsChange): void {
  setEdits((all) => {
    const left = { ...all };
    for (const key of keysOf(sent)) {
      if (left[key] === sent[key]) {
        delete left[key];
      }
    }
    return left;
  });
}

const isKey = (name: string, sent: SettingsChange): name is SettingKey => name in sent;
export const keysOf = (sent: SettingsChange): Array<SettingKey> => Object.keys(sent).filter((name) => isKey(name, sent));

/** Whether it was set at the start, and no file can change that. */
export const isFixedBy = (source: SettingSource): boolean => source === "flag" || source === "env";

const same = (one: unknown, other: unknown): boolean => JSON.stringify(one) === JSON.stringify(other);

export function createForm(document: () => SettingsDocument): Form {
  const cache = (): number => {
    const { value, default: usual, config } = document().settings.cache;
    const all = edits();
    if (!("cache" in all)) {
      return value;
    }
    return all.cache === undefined ? (config?.value ?? value) : (all.cache ?? usual);
  };
  /** Unless somebody has set it, the preload follows the edits of the memory. */
  const settings = (): SettingsDocument["settings"] => {
    const all = document().settings;
    const half = Math.floor(cache() / 2);
    const value = all.preload.source === "default" ? half : all.preload.value;
    return { ...all, preload: { ...all.preload, value, default: half } };
  };
  /** With the preload lowered to the memory. The edit itself stays: the memory may be typed digit by digit. */
  const lowered = (): SettingsChange => {
    const all = edits();
    const { source, value } = document().settings.preload;
    // One in the file is left alone when the memory only goes back to what it was at the start.
    const follows = source === "session" || (source === "file" && all.cache !== undefined);
    const own = !("preload" in all) && "cache" in all && follows ? value : all.preload;
    return own && own > cache() ? { ...all, preload: cache() } : all;
  };
  const of = <K extends SettingKey>(key: K): SettingsDocument["settings"][K] => settings()[key];
  const saved: Read = (key) => of(key).value;
  const defaultOf: Read = (key) => of(key).default;
  const configOf: Read = (key) => {
    const { config, value, default: usual } = of(key);
    if (config?.source === "default") {
      // Not `config.value`: the usual preload goes by the memory there is by then.
      return usual;
    }
    return config?.value === undefined ? value : config.value;
  };
  const now: Read = (key) => {
    const all = lowered();
    return key in all ? (all[key] === undefined ? configOf(key) : (all[key] ?? defaultOf(key))) : saved(key);
  };
  const isPassing: Form["isPassing"] = (key) => {
    const { source, config } = of(key);
    const all = edits();
    if (key in all) {
      return all[key] !== undefined && (!document().writable || isFixedBy(config?.source ?? source));
    }
    return source === "session";
  };
  const change: Form["change"] = (key, value) => {
    const { source } = of(key);
    const kept = value === undefined ? source !== "session" : same(value, saved(key)) || (value === null && source === "default");
    const back = source === "session" && same(value, configOf(key));
    setEdits((all) => {
      const { [key]: _, ...others } = all;
      return kept ? others : { ...others, [key]: back ? undefined : value };
    });
    setErrors((all) => ({ ...all, [key]: undefined }));
  };
  return { document, saved, now, defaultOf, configOf, isPassing, edits: lowered, change };
}
