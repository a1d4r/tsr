import { createSignal } from "solid-js";

export type Route = { page: "torrents" } | { page: "torrent"; hash: string } | { page: "settings" };

export const TORRENTS = "#/";
export const SETTINGS = "#/settings";
export const torrentHref = (hash: string): string => `#/torrent/${hash}`;

export function parse(address: string): Route {
  const hash = /^#\/torrent\/([0-9a-f]{40})$/i.exec(address)?.[1];
  if (hash) {
    return { page: "torrent", hash: hash.toLowerCase() };
  }
  return { page: address === SETTINGS ? "settings" : "torrents" };
}

export const [route, setRoute] = createSignal<Route>(parse(globalThis.location?.hash ?? ""));

export function go(href: string): void {
  location.hash = href;
}
