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
  /** Whether the preload is a new number, or an old one next to a new size of the memory. */
  ownPreload: () => boolean;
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
  const of = <K extends SettingKey>(key: K): SettingsDocument["settings"][K] => document().settings[key];
  const saved: Read = (key) => of(key).value;
  const defaultOf: Read = (key) => of(key).default;
  const now: Read = (key) => {
    const edit = edits()[key];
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
  const ownPreload = (): boolean => {
    const { cache, preload } = edits();
    return preload === undefined ? cache !== undefined && of("preload").source === "file" : preload !== null;
  };
  return { document, saved, now, defaultOf, ownPreload, change };
}
