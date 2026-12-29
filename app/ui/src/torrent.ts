import { percent } from "./format.ts";
import { t } from "./text.ts";
import type { Torrent } from "./types.ts";

export const nameOf = (torrent: Torrent): string => torrent.title || torrent.name || torrent.hash;

/** How much of what is preloaded is there, from 0 to 1. */
export const preloaded = (torrent: Torrent): number => Math.min(1, (torrent.preloaded_bytes ?? 0) / (torrent.preload_size || 1));

export function stateOf(torrent: Torrent): string {
  switch (torrent.stat) {
    case 1:
      return t().metadata;
    case 2:
      return t().preloading(percent(preloaded(torrent)));
    case 3:
      return t().working;
    case 5:
      return torrent.torrent_size ? t().closed : t().unknown;
  }
}
