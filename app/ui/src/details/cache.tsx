import type { JSX } from "@solidjs/web";
import { createEffect, onSettled, Show } from "solid-js";
import { getCache } from "../api.ts";
import { size } from "../format.ts";
import { createPoll } from "../state.ts";
import type { Cache } from "../types.ts";
import { grid } from "./media.ts";
import { t } from "./text.ts";

function draw(canvas: HTMLCanvasElement, cache: Cache): void {
  const count = cache.PiecesCount ?? 0;
  const context = canvas.getContext("2d");
  if (!context || count === 0 || canvas.clientWidth === 0) {
    return;
  }
  const { cell, columns, rows, share } = grid(canvas.clientWidth, count);
  const scale = window.devicePixelRatio;
  canvas.width = Math.round(canvas.clientWidth * scale);
  canvas.height = Math.round(rows * cell * scale);
  canvas.style.height = `${rows * cell}px`;
  context.scale(scale, scale);
  const style = getComputedStyle(canvas);
  const paint = (color: string, from: number, to = from): void => {
    context.fillStyle = style.getPropertyValue(color);
    const last = Math.min(Math.floor(to / share), Math.ceil(count / share) - 1);
    for (let at = Math.floor(from / share); at <= last; at += 1) {
      context.fillRect((at % columns) * cell, Math.floor(at / columns) * cell, cell - 1, cell - 1);
    }
  };
  paint("--line", 0, count - 1);
  for (const reader of cache.Readers ?? []) {
    paint("--window", reader.Start, reader.End - 1);
  }
  const pieces = Object.values(cache.Pieces ?? {});
  for (const done of [false, true]) {
    for (const piece of pieces.filter((one) => one.Completed === done)) {
      paint(done ? "--whole" : "--part", piece.Id);
    }
  }
  for (const reader of cache.Readers ?? []) {
    paint("--reader", reader.Reader);
  }
}

/** Every piece of the torrent, with those in the cache and those being read. */
export function CacheMap(props: { hash: string }): JSX.Element {
  const poll = createPoll(() => getCache(props.hash), { every: 1000 });
  let canvas: HTMLCanvasElement | undefined;
  let frame = 0;
  const redraw = (): void => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const cache = poll.data();
      if (canvas && cache) {
        draw(canvas, cache);
      }
    });
  };
  createEffect(poll.data, redraw);
  onSettled(() => {
    const observer = new ResizeObserver(redraw);
    if (canvas) {
      observer.observe(canvas);
    }
    return () => {
      observer.disconnect();
      cancelAnimationFrame(frame);
    };
  });
  const summary = (): string => {
    const { Filled = 0, Capacity = 0, PiecesCount = 0, PiecesLength = 0, Readers = [] } = poll.data() ?? {};
    return PiecesCount === 0
      ? ""
      : [t().filled(size(Filled), size(Capacity)), t().pieces(PiecesCount, size(PiecesLength)), t().readers(Readers.length)].join(" · ");
  };
  const spoken = (): string => {
    const at = (poll.data()?.Readers ?? []).map((reader) => reader.Reader + 1).join(", ");
    return at ? `${summary()}, ${t().readersAt(at)}` : summary();
  };
  return (
    <section class="cache">
      <h2>{t().cache}</h2>
      <p class="muted">{summary()}</p>
      <canvas ref={canvas} role="img" aria-label={spoken()} />
      <Show when={summary()}>
        <p class="legend note">
          <span class="whole">{t().whole}</span>
          <span class="part">{t().part}</span>
          <span class="window">{t().window}</span>
          <span class="reader">{t().reader}</span>
        </p>
      </Show>
    </section>
  );
}
