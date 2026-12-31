import type { JSX } from "@solidjs/web";
import { date, percent, size, speed } from "../format.ts";
import { lang } from "../i18n.ts";
import { Bars, Facts } from "./chart.tsx";
import { t } from "./text.ts";
import type { Stats, StatsTorrent } from "./types.ts";
import { bytes, millis, yes } from "./values.ts";

const limit = (value?: number): string => (value === undefined ? t().unlimited : speed(value));

export function Network(props: { stats: Stats }): JSX.Element {
  const net = (): Stats["network"] => props.stats.network;
  return (
    <div class="boxes">
      <Facts
        title={t().ports}
        items={[
          [t().peerPort, net().port],
          [t().peerPortV6, net().port_v6],
          [t().chosenPort, net().chosen_port || t().anyPort],
          [t().tcpListening, yes(net().tcp_listening)],
          ["uTP", yes(net().utp)],
          ["PEX", yes(net().pex)],
          [t().ipv6, yes(net().ipv6)],
          [t().downloadLimit, limit(net().download_limit)],
          [t().uploadLimit, limit(net().upload_limit)],
          [t().peersMost, net().connections_limit],
          [t().utpSockets, net().utp_connections],
          [t().utpMemory, size(net().utp_memory)],
          [t().announcing, `${net().announcing} / 64`],
        ]}
      />
      <Facts
        title={t().dht}
        items={
          net().dht_on
            ? [
                [t().nodes, net().dht.nodes],
                [t().searches, net().dht.searches],
                [t().flights, net().dht.in_flight],
                [t().queries, net().dht.queries],
                [t().answers, net().dht.answers],
              ]
            : [[t().dht, t().off]]
        }
      />
      <Facts
        title={t().addressesHere}
        items={[
          ["HTTP", net().http_address],
          ["HTTPS", net().https_address],
          [t().mdns, net().mdns_name],
        ]}
      />
      <Bars
        title={`${t().dials}: ${t().ok}`}
        counts={{
          [t().outTcp]: net().dials.tcp,
          [t().outUtp]: net().dials.utp,
          [t().theirs]: net().dials.incoming,
          [t().ofEncrypted]: net().dials.encrypted,
        }}
      />
      <Bars
        title={`${t().dials}: ${t().notOk}`}
        counts={{
          [t().outTcp]: net().dials.tcp_failed,
          [t().outUtp]: net().dials.utp_failed,
          [t().theirs]: net().dials.incoming_failed,
        }}
      />
      <Bars title={t().transport} counts={props.stats.clients.transport} />
      <Bars title={t().encryption} counts={props.stats.clients.encryption} />
      <Bars title={t().directions} counts={props.stats.clients.direction} />
    </div>
  );
}

const sum = (torrents: ReadonlyArray<StatsTorrent>, of: (torrent: StatsTorrent) => number): number =>
  torrents.reduce((all, torrent) => all + of(torrent), 0);

export function Cache(props: { stats: Stats }): JSX.Element {
  const cache = (): Stats["network"]["cache"] => props.stats.network.cache;
  const torrents = (): Array<StatsTorrent> => props.stats.torrents;
  const categories = (): Record<string, number> => {
    const counts: Record<string, number> = {};
    for (const torrent of torrents()) {
      const name = torrent.category || t().noCategory;
      counts[name] = (counts[name] ?? 0) + 1;
    }
    return counts;
  };
  const holders = (): Record<string, number> =>
    Object.fromEntries(
      torrents().flatMap((torrent) => (torrent.buffer ? [[torrent.title || torrent.hash.slice(0, 8), torrent.buffer]] : [])),
    );
  const storedIn = (place: "folder" | "s3"): string =>
    size(sum(torrents(), (torrent) => (torrent.storage === place ? (torrent.stored ?? 0) : 0)));
  return (
    <div class="boxes">
      <Facts
        title={t().cacheState}
        items={[
          [t().held, `${size(cache().held)} · ${percent(Math.min(1, cache().held / (cache().limit || 1)))}`],
          [t().limit, size(cache().limit)],
          [t().slabs, cache().slabs],
          [t().readerCount, cache().readers],
          [t().unjudged, cache().unjudged],
          [t().hasher, yes(cache().hasher)],
          [t().ahead, percent(cache().read_ahead / 100)],
        ]}
      />
      <Bars title={t().cacheShare} counts={holders()} format={size} />
      <Facts
        title={t().library}
        items={[
          [t().inList, torrents().length],
          [t().openNow, torrents().filter((torrent) => torrent.open).length],
          [t().allSize, size(sum(torrents(), (torrent) => torrent.size))],
          [t().inFolder, storedIn("folder")],
          [t().inS3, storedIn("s3")],
          [t().viewed, sum(torrents(), (torrent) => torrent.viewed)],
          [t().added, torrents().length > 0 ? date(Math.max(...torrents().map((torrent) => torrent.added))) : ""],
        ]}
      />
      <Bars title={t().categories} counts={categories()} />
    </div>
  );
}

const lasting = (seconds: number): string => {
  const days = Math.floor(seconds / 86_400);
  return `${days ? `${days.toLocaleString(lang())}d ` : ""}${millis((seconds % 86_400) * 1000)}`;
};

export function System(props: { stats: Stats }): JSX.Element {
  const server = (): Stats["server"] => props.stats.server;
  const http = (): Stats["http"] => props.stats.http;
  const log = (): Stats["log"] => props.stats.log;
  return (
    <div class="boxes">
      <Facts
        title={t().machine}
        items={[
          [t().version, server().version],
          [t().system, server().system],
          [t().uptime, lasting(server().uptime)],
          [t().takenMemory, bytes(server().memory)],
          [t().allMemory, bytes(server().memory_total)],
          [t().cpuTime, server().cpu_millis === undefined ? "" : lasting((server().cpu_millis ?? 0) / 1000)],
          [t().processors, server().processors],
          [t().threads, server().threads],
          [t().descriptors, server().descriptors],
          [t().load, server().load],
        ]}
      />
      <Facts
        title={t().http}
        items={[
          [t().openConnections, `${http().connections} / ${http().most}`],
          [t().requests, http().requests],
          [t().success, http().ok],
          [t().redirected, http().redirected],
          [t().refused, http().refused],
          [t().denied, http().denied],
          [t().serverErrors, http().failed],
          [t().sent, size(http().sent)],
        ]}
      />
      <Facts
        title={t().journal}
        items={[
          [t().lines, log().lines],
          [t().warnings, log().warnings],
          [t().errors, log().errors],
          [t().lost, log().lost],
        ]}
      />
    </div>
  );
}
