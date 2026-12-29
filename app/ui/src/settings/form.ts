import { createSignal } from "solid-js";
import type { SettingKey, SettingsChange, SettingsDocument } from "../types.ts";
import type { Mistakes, Read } from "./rules.ts";

export type Form = {
  document: () => SettingsDocument;
  /** What is in force or waits for a restart. */
  saved: Read;
  /** The same with the edits. */
  now: Read;
  defaultOf: Read;
  /** The edits as they are to be sent. */
  edits: () => SettingsChange;
  /** What an edit makes of a setting; `null` is the default. */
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
const keysOf = (sent: SettingsChange): Array<SettingKey> => Object.keys(sent).filter((name) => isKey(name, sent));

const same = (one: unknown, other: unknown): boolean => JSON.stringify(one) === JSON.stringify(other);

export function createForm(document: () => SettingsDocument): Form {
  const cache = (): number => {
    const { value, default: usual } = document().settings.cache;
    const edit = edits().cache;
    return edit === undefined ? value : (edit ?? usual);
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
    const own = all.preload === undefined && all.cache !== undefined && source === "file" ? value : all.preload;
    return own && own > cache() ? { ...all, preload: cache() } : all;
  };
  const of = <K extends SettingKey>(key: K): SettingsDocument["settings"][K] => settings()[key];
  const saved: Read = (key) => of(key).value;
  const defaultOf: Read = (key) => of(key).default;
  const now: Read = (key) => {
    const edit = lowered()[key];
    return edit === undefined ? saved(key) : (edit ?? defaultOf(key));
  };
  const change: Form["change"] = (key, value) => {
    const kept = same(value, saved(key)) || (value === null && of(key).source === "default");
    setEdits((all) => {
      const { [key]: _, ...others } = all;
      return kept ? others : { ...others, [key]: value };
    });
    setErrors((all) => ({ ...all, [key]: undefined }));
  };
  return { document, saved, now, defaultOf, edits: lowered, change };
}
