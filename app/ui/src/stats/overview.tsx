import type { JSX } from "@solidjs/web";
import { size, speed } from "../format.ts";
import { Bars, Chart, Facts, Tile } from "./chart.tsx";
import { Table } from "./table.tsx";
import { t } from "./text.ts";
import type { Stats, Watcher } from "./types.ts";
import { bytes, millis, ratio, statsOf } from "./values.ts";

const share = (value: number): string => `${value}%`;

export function Overview(props: { stats: Stats }): JSX.Element {
  const server = (): Stats["server"] => props.stats.server;
  const tally = (): Stats["network"]["tally"] => props.stats.network.tally;
  const history = (name: string): Array<number> => props.stats.history[name] ?? [];
  return (
    <>
      <div class="tiles">
        <Tile name={t().download} value={speed(server().download_speed)} sub={size(server().downloaded)} />
        <Tile name={t().upload} value={speed(server().upload_speed)} sub={size(server().uploaded)} />
        <Tile name={t().peerCount} value={server().peers} sub={`DHT ${props.stats.network.dht.nodes}`} />
        <Tile name={t().viewers} value={server().viewers} sub={`${t().torrents}: ${server().torrents}`} />
        <Tile name={t().buffer} value={size(server().buffer)} sub={`/ ${size(server().buffer_limit)}`} />
        {server().memory === undefined ? null : (
          <Tile name={t().memory} value={bytes(server().memory)} sub={bytes(server().memory_total)} />
        )}
      </div>
      <div class="charts">
        <Chart
          title={t().speeds}
          period={props.stats.period}
          format={speed}
          series={[
            { name: t().download, values: history("download") },
            { name: t().upload, values: history("upload") },
          ]}
        />
        <Chart
          title={t().peerCount}
          period={props.stats.period}
          format={String}
          series={[
            { name: t().peerCount, values: history("peers") },
            { name: t().utpPeers, values: history("utp") },
          ]}
        />
        <Chart title={t().buffer} period={props.stats.period} format={size} series={[{ name: t().buffer, values: history("buffer") }]} />
        <Chart
          title={t().viewers}
          period={props.stats.period}
          format={String}
          series={[{ name: t().viewers, values: history("viewers") }]}
        />
        <Chart title={t().busy} period={props.stats.period} format={share} series={[{ name: t().busy, values: history("busy") }]} />
        <Chart
          title={t().connections}
          period={props.stats.period}
          format={String}
          series={[{ name: t().connections, values: history("connections") }]}
        />
        {/* Where the system does not tell, there is nothing to draw. */}
        {server().memory === undefined ? null : (
          <Chart
            title={t().takenMemory}
            period={props.stats.period}
            format={size}
            series={[{ name: t().memory, values: history("memory") }]}
          />
        )}
        {server().cpu_millis === undefined ? null : (
          <Chart title={t().cpu} period={props.stats.period} format={share} series={[{ name: t().cpu, values: history("cpu") }]} />
        )}
      </div>
      <Table<Watcher>
        title={t().watching}
        empty={t().nobody}
        rows={props.stats.watchers}
        id={(one) => `${one.client} ${one.hash} ${one.file}`}
        columns={[
          { name: t().client, cell: (one) => one.client, text: true },
          { name: t().torrent, cell: (one) => <a href={statsOf(one.hash)}>{one.title || one.hash.slice(0, 8)}</a>, text: true },
          { name: t().file, cell: (one) => one.file, text: true },
          { name: t().given, cell: (one) => size(one.given), by: (one) => one.given },
          { name: t().waited, cell: (one) => millis(one.waited), by: (one) => one.waited },
          { name: t().lasted, cell: (one) => millis(one.lasted), by: (one) => one.lasted },
          { name: t().connections, cell: (one) => one.connections, by: (one) => one.connections },
        ]}
      />
      <div class="boxes">
        <Facts
          title={t().totals}
          items={[
            [t().downloaded, size(server().downloaded)],
            [t().uploaded, size(server().uploaded)],
            [t().ratio, ratio(server().uploaded, server().downloaded)],
            [t().wasted, size(tally().wasted)],
            [t().verified, tally().verified],
            [t().corrupt, tally().corrupt],
            [t().repeats, tally().repeats],
            [t().evicted, tally().evicted],
          ]}
        />
        <Bars title={t().programs} counts={props.stats.clients.programs} />
        <Bars title={t().sources} counts={props.stats.clients.source} />
        <Bars title={t().transport} counts={props.stats.clients.transport} />
      </div>
    </>
  );
}
