import "./details.css";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, Show } from "solid-js";
import { baseName, errorMessage, getTorrent, isApiError, listViewed, magnetUrl, playlistUrl, preloadFile, setViewed } from "../api.ts";
import { date, percent, size, speed } from "../format.ts";
import { TORRENTS } from "../nav.ts";
import { createPoll } from "../state.ts";
import type { Torrent, TorrentFile } from "../types.ts";
import { Button, IconButton, LinkButton } from "../ui/button.tsx";
import { notify, notifyError } from "../ui/notice.tsx";
import { ErrorNote, Progress, Spinner } from "../ui/status.tsx";
import { CacheMap } from "./cache.tsx";
import { CopyButton } from "./copy-button.tsx";
import { copyLink, Files } from "./files.tsx";
import { episodes, folders, upNext } from "./media.ts";
import { FileDialog, preloaded } from "./player.tsx";
import { t } from "./text.ts";

/** In place of a file, as in TorrServer. */
const ALL = -1;

function state(torrent: Torrent): string {
  switch (torrent.stat) {
    case 1:
      return t().asking;
    case 2:
      return `${t().preloading} ${percent(preloaded(torrent))}`;
    case 3:
      return t().working;
    case 5:
      return t().closed;
  }
}

function Fact(props: { name: string; children: string }): JSX.Element {
  return (
    <div>
      <dt>{props.name}</dt>
      <dd>{props.children}</dd>
    </div>
  );
}

function Facts(props: { torrent: Torrent }): JSX.Element {
  const peers = (): string => t().ofKnown(String(props.torrent.active_peers ?? 0), String(props.torrent.total_peers ?? 0));
  return (
    <dl class="facts">
      <Fact name={t().download}>{speed(props.torrent.download_speed ?? 0)}</Fact>
      <Fact name={t().upload}>{speed(props.torrent.upload_speed ?? 0)}</Fact>
      <Fact name={t().peers}>{peers()}</Fact>
      <Fact name={t().seeds}>{String(props.torrent.connected_seeders ?? 0)}</Fact>
      <Fact name={t().loaded}>{size(props.torrent.bytes_read ?? 0)}</Fact>
      <Fact name={t().given}>{size(props.torrent.bytes_written ?? 0)}</Fact>
    </dl>
  );
}

function Poster(props: { src: string }): JSX.Element {
  const [broken, setBroken] = createSignal("");
  return (
    <Show when={props.src && props.src !== broken()}>
      <img class="poster" src={props.src} alt="" referrerpolicy="no-referrer" onError={() => setBroken(props.src)} />
    </Show>
  );
}

async function load(hash: string): Promise<Torrent> {
  try {
    return await getTorrent(hash);
  } catch (error) {
    throw isApiError(error) && error.status === 404 ? new Error(t().missing) : error;
  }
}

export function Details(props: { hash: string }): JSX.Element {
  const poll = createPoll(() => load(props.hash));
  const marks = createPoll(() => listViewed(props.hash), { every: 5000 });
  const [opened, setOpened] = createSignal<{ file: TorrentFile; play: boolean } | undefined>();

  // Every answer has the files anew, but they never change once known.
  const files = createMemo(() => poll.data()?.file_stats, { equals: (a, b) => a?.length === b?.length });
  const tree = createMemo(() => folders(files() ?? []));
  const watchable = createMemo(() => episodes(tree()));
  const viewed = createMemo(() => new Set(marks.data()?.map((mark) => mark.file_index)));
  const next = createMemo(() => upNext(watchable(), viewed()) ?? watchable()[0]);
  // The marks tell which folder to open first.
  const ready = (): boolean => files() !== undefined && (marks.data() !== undefined || marks.error() !== "");

  createEffect(
    () => poll.data()?.title,
    (title) => {
      if (title) {
        document.title = `${title} · TSR`;
      }
    },
  );

  const mark = async (file: number, seen: boolean): Promise<void> => {
    try {
      await setViewed(props.hash, file, seen);
    } catch (error) {
      notifyError(errorMessage(error));
    }
    await marks.refresh();
  };
  const preload = async (file: TorrentFile): Promise<void> => {
    const answer = preloadFile(props.hash, file.id);
    void poll.refresh();
    try {
      await answer;
      notify(t().preloaded(baseName(file.path)));
    } catch (error) {
      notifyError(errorMessage(error));
    }
  };

  return (
    <div class="details">
      <LinkButton href={TORRENTS} kind="quiet" icon="back">
        {t().toList}
      </LinkButton>
      <ErrorNote text={poll.error() || marks.error()} onRetry={() => void Promise.all([poll.refresh(), marks.refresh()])} />
      <Show when={poll.data()} fallback={<Show when={!poll.error()}>{<Spinner />}</Show>}>
        {(torrent) => (
          <>
            <header class="head">
              <Poster src={torrent().poster} />
              <div class="about">
                <h1>{torrent().title || torrent().name || t().title}</h1>
                <Show when={torrent().name && torrent().name !== torrent().title}>
                  <p class="note">{torrent().name}</p>
                </Show>
                <p class="muted" role="status">
                  {state(torrent())}
                </p>
                <Show when={torrent().stat === 2}>
                  <Progress value={preloaded(torrent())} label={t().preloading} />
                </Show>
                <p class="muted">
                  {t().size} {size(torrent().torrent_size ?? 0)} · {t().added} {date(torrent().timestamp)}
                </p>
              </div>
              <Facts torrent={torrent()} />
              <div class="actions">
                <Show when={next()}>
                  {(file) => (
                    <Button kind="primary" icon="play" onClick={() => setOpened({ file: file(), play: true })}>
                      <span class="cut">
                        {file() === watchable()[0] ? t().watch : t().watchNext}
                        <Show when={watchable().length > 1}>: {baseName(file().path)}</Show>
                      </span>
                    </Button>
                  )}
                </Show>
                <Show when={watchable().length > 0}>
                  <LinkButton href={playlistUrl(props.hash, torrent().title)} icon="list" download={`${torrent().title}.m3u`}>
                    {t().playlist}
                  </LinkButton>
                </Show>
                <CopyButton text={magnetUrl(props.hash, torrent().title)}>{t().copyMagnet}</CopyButton>
              </div>
              <p class="hash">
                <span class="muted">{t().hash}</span>
                <code>{props.hash}</code>
                <IconButton icon="copy" label={t().copyHash} onClick={() => void copyLink(props.hash)} />
              </p>
            </header>
            <Show when={ready()} fallback={<Spinner label={files() ? undefined : t().asking} />}>
              <section>
                <div class="bar">
                  <h2>{t().files}</h2>
                  <span class="muted">{t().count(files()?.length ?? 0)}</span>
                  <Show when={viewed().size > 0}>
                    <Button kind="quiet" onClick={() => void mark(ALL, false)}>
                      {t().clearViewed}
                    </Button>
                  </Show>
                </div>
                <Files
                  hash={props.hash}
                  folders={tree()}
                  viewed={viewed()}
                  next={next()}
                  onOpen={(file, play) => setOpened({ file, play })}
                  onMark={(file, seen) => void mark(file.id, seen)}
                />
              </section>
              <CacheMap hash={props.hash} />
            </Show>
            <Show when={opened()} keyed>
              {(shown) => (
                <FileDialog
                  torrent={torrent()}
                  file={shown.file}
                  play={shown.play}
                  onPreload={() => void preload(shown.file)}
                  onClose={() => setOpened(undefined)}
                />
              )}
            </Show>
          </>
        )}
      </Show>
    </div>
  );
}
