import { lang } from "../i18n.ts";
import type { Torrent } from "../types.ts";

export const SORTS = ["added", "name", "size"] as const;
export type Sort = (typeof SORTS)[number];

export type Filter = {
  search: string;
  /** `undefined` for any; an empty one is of torrents without a category. */
  category: string | undefined;
  sort: Sort;
};

export const nameOf = (torrent: Torrent): string => torrent.title || torrent.name || torrent.hash;

/** Has every word looked for and is of the category, in the order chosen. */
export function pick(torrents: ReadonlyArray<Torrent>, { search, category, sort }: Filter): Array<Torrent> {
  const words = search.toLowerCase().split(/\s+/);
  const { compare } = new Intl.Collator(lang(), { numeric: true });
  const orders: Record<Sort, (a: Torrent, b: Torrent) => number> = {
    added: (a, b) => b.timestamp - a.timestamp,
    name: (a, b) => compare(nameOf(a), nameOf(b)),
    size: (a, b) => (b.torrent_size ?? 0) - (a.torrent_size ?? 0),
  };
  return (
    torrents
      .filter((torrent) => {
        const names = `${torrent.title} ${torrent.name ?? ""}`.toLowerCase();
        return (category === undefined || torrent.category === category) && words.every((word) => names.includes(word));
      })
      // The server keeps no order, so equal ones would change places.
      .sort((a, b) => orders[sort](a, b) || (a.hash < b.hash ? -1 : 1))
  );
}

/** What was typed, one link or hash on a line. */
export const readLinks = (text: string): Array<string> => [
  ...new Set(
    text
      .split("\n")
      .map((line) => line.trim())
      .filter(Boolean),
  ),
];

/** Whether the server can make something of it: a magnet link, a web address or a hash. */
export const isLink = (line: string): boolean => /^(magnet:\?.+|https?:\/\/.+|[\da-f]{40}|[a-z2-7]{32})$/i.test(line);
