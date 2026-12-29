import { createSignal } from "solid-js";
import { listTorrents } from "../api.ts";
import { nameOf } from "../torrent.ts";
import type { Torrent } from "../types.ts";
import { notifyError } from "../ui/notice.tsx";
import { lost } from "./list.ts";
import { t } from "./text.ts";

// Outlives the section: back from a torrent, the list is as it was left.
let last: Array<Torrent> | undefined;
// Those taken away here: nobody has to be told that they are gone.
const dismissed = new Set<string>();

/** Counts the times torrents were added, for the list to ask at once. */
export const [additions, setAdditions] = createSignal(0);

export const lastList = (): Array<Torrent> | undefined => last;

export const isListed = (hash: string): boolean => last?.some((torrent) => torrent.hash === hash) ?? false;

export const dismiss = (hash: string): void => void dismissed.add(hash);

/** It may be the one that was dismissed before. */
export const expect = (hash: string): void => void dismissed.delete(hash);

export async function loadList(): Promise<Array<Torrent>> {
  const now = await listTorrents();
  const gone = lost(last ?? [], now, dismissed);
  last = now;
  if (gone.length > 0) {
    notifyError(t().lost(gone.map(nameOf).join(", ")));
  }
  return now;
}
