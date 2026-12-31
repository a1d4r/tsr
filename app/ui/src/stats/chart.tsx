import type { JSX } from "@solidjs/web";
import { createSignal, For, Show } from "solid-js";
import { clock } from "../format.ts";
import { t } from "./text.ts";

export type Series = { name: string; values: ReadonlyArray<number> };

type ChartProps = {
  title: string;
  /** One or two, in the same units: there is one scale. */
  series: ReadonlyArray<Series>;
  format: (value: number) => string;
  /** Seconds between two values. */
  period: number;
};

/** As many as the server keeps: the chart does not move its scale while it fills. */
const SAMPLES = 180;

function path(values: ReadonlyArray<number>, top: number): string {
  const start = SAMPLES - values.length;
  return values.map((value, at) => `${at ? "L" : "M"}${start + at} ${(100 - (value / top) * 96).toFixed(2)}`).join("");
}

/** The last quarter of an hour of a number, the newest at the right. */
export function Chart(props: ChartProps): JSX.Element {
  const [at, setAt] = createSignal<number | undefined>();
  const length = (): number => Math.max(0, ...props.series.map((one) => one.values.length));
  const peak = (): number => Math.max(0, ...props.series.flatMap((one) => [...one.values]));
  const top = (): number => peak() || 1;
  const shown = (one: Series): number => {
    const index = at();
    return one.values[index ?? one.values.length - 1] ?? 0;
  };
  const when = (): string => {
    const index = at();
    return index === undefined ? t().now : `−${clock((length() - 1 - index) * props.period)}`;
  };
  const point = (event: PointerEvent & { currentTarget: Element }): void => {
    const box = event.currentTarget.getBoundingClientRect();
    const index = Math.round(((event.clientX - box.left) / box.width) * (SAMPLES - 1)) - (SAMPLES - length());
    setAt(length() > 0 ? Math.min(length() - 1, Math.max(0, index)) : undefined);
  };
  const told = (): string =>
    `${props.title}: ${props.series.map((one) => `${one.name} ${props.format(one.values[one.values.length - 1] ?? 0)}`).join(", ")}. ${t().most} ${props.format(peak())}`;
  return (
    <figure class="chart">
      <figcaption>
        <h3>{props.title}</h3>
        <span class="muted">
          {t().most} {props.format(peak())}
        </span>
      </figcaption>
      <p class="keys">
        <For each={props.series} keyed={false}>
          {(one, index) => (
            <span class={`key s${index + 1}`}>
              <Show when={props.series.length > 1}>{one().name} </Show>
              <b>{props.format(shown(one()))}</b>
            </span>
          )}
        </For>
        <span class="muted">{when()}</span>
      </p>
      <svg
        viewBox={`0 0 ${SAMPLES - 1} 100`}
        preserveAspectRatio="none"
        role="img"
        aria-label={told()}
        onPointerMove={point}
        onPointerDown={point}
        onPointerLeave={() => setAt(undefined)}
      >
        <path class="grid" d={`M0 4H${SAMPLES - 1}M0 52H${SAMPLES - 1}M0 99.5H${SAMPLES - 1}`} />
        <For each={props.series} keyed={false}>
          {(one, index) => <path class={`line s${index + 1}`} d={path(one().values, top())} />}
        </For>
        <Show when={at() !== undefined}>
          <path class="cross" d={`M${SAMPLES - length() + (at() ?? 0)} 0V100`} />
        </Show>
      </svg>
      <p class="axis muted">
        <span>{t().lastMinutes(Math.round((SAMPLES * props.period) / 60))}</span>
        <Show when={length() === 0}>
          <span>{t().noData}</span>
        </Show>
      </p>
    </figure>
  );
}

/** Shares of a whole as bars, the largest first. */
export function Bars(props: { title: string; counts: Record<string, number>; format?: (value: number) => string }): JSX.Element {
  const rows = (): Array<[string, number]> => Object.entries(props.counts).sort((a, b) => b[1] - a[1]);
  const top = (): number => Math.max(1, ...rows().map(([, count]) => count));
  return (
    <section class="card-box bars">
      <h3>{props.title}</h3>
      <Show when={rows().length > 0} fallback={<p class="muted">{t().empty}</p>}>
        <ul>
          <For each={rows()} keyed={([name]) => name}>
            {(row) => (
              <li>
                <span class="label" title={row()[0]}>
                  {row()[0]}
                </span>
                <span class="value">{props.format ? props.format(row()[1]) : row()[1]}</span>
                <span class="track" aria-hidden="true">
                  <span style={{ width: `${(row()[1] / top()) * 100}%` }} />
                </span>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </section>
  );
}

/** Names with their numbers; what has no value is left out. */
export function Facts(props: { title: string; items: ReadonlyArray<readonly [string, string | number | undefined]> }): JSX.Element {
  return (
    <section class="card-box">
      <h3>{props.title}</h3>
      <dl class="facts">
        <For each={props.items.filter(([, value]) => value !== undefined && value !== "")} keyed={([name]) => name}>
          {(item) => (
            <div>
              <dt>{item()[0]}</dt>
              <dd>{item()[1]}</dd>
            </div>
          )}
        </For>
      </dl>
    </section>
  );
}

/** A large number. */
export function Tile(props: { name: string; value: string | number; sub?: string }): JSX.Element {
  return (
    <div class="tile">
      <span class="muted">{props.name}</span>
      <b>{props.value}</b>
      <span class="muted">{props.sub}</span>
    </div>
  );
}
