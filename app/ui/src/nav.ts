import { createSignal } from "solid-js";

export type Route = { page: "torrents" } | { page: "torrent"; hash: string };

export const TORRENTS = "#/";
export const torrentHref = (hash: string): string => `#/torrent/${hash}`;

export function parse(address: string): Route {
  const hash = /^#\/torrent\/([0-9a-f]{40})$/i.exec(address)?.[1];
  if (hash) {
    return { page: "torrent", hash: hash.toLowerCase() };
  }
  return { page: "torrents" };
}

export const [route, setRoute] = createSignal<Route>(parse(globalThis.location?.hash ?? ""));

/** Goes on by itself: `hashchange` is left for the reader, who closes the settings by it. */
export function go(href: string): void {
  history.pushState(null, "", href);
  setRoute(parse(href));
}

let handedOver = -Infinity;

/** To a player of this device: to the browser it looks like leaving, but the page stays. */
export const handOver = (): void => void (handedOver = performance.now());

// Firefox tells of leaving a little after the click.
export const isHandingOver = (): boolean => performance.now() - handedOver < 1000;
