import type { JSX } from "@solidjs/web";
import { createSignal, For, onSettled, Show, untrack } from "solid-js";
import { baseName, playlistUrl, streamUrl } from "../api.ts";
import { percent } from "../format.ts";
import type { Torrent, TorrentFile } from "../types.ts";
import { Button, LinkButton } from "../ui/button.tsx";
import { Dialog } from "../ui/dialog.tsx";
import { focusable } from "../ui/focus.ts";
import { ErrorNote } from "../ui/status.tsx";
import { CopyButton } from "./copy-button.tsx";
import { extension, kind, players, playsHere } from "./media.ts";
import { t } from "./text.ts";

// How remotes of TV sets name the button that leaves.
const BACK = new Set(["BrowserBack", "GoBack", "XF86Back"]);

function Video(props: { src: string; onError: () => void; onBelow: () => void }): JSX.Element {
  let video: HTMLVideoElement | undefined;
  onSettled(() => {
    const shown = video;
    shown?.focus();
    return () => {
      // Taken off the page it would go on loading, and the server would keep reading for it.
      shown?.removeAttribute("src");
      shown?.load();
    };
  });
  return (
    <video
      ref={video}
      class="player"
      src={props.src}
      controls
      autoplay
      playsinline
      onError={() => {
        if (video?.hasAttribute("src")) {
          props.onError();
        }
      }}
      onKeyDown={(event) => {
        // The player keeps the arrows, and a remote has nothing else to leave it with.
        if (event.key === "ArrowDown" && document.documentElement.dataset.tv !== undefined) {
          event.preventDefault();
          props.onBelow();
        }
      }}
    />
  );
}

type FileDialogProps = {
  torrent: Torrent;
  file: TorrentFile;
  /** Whether to start at once. */
  play: boolean;
  onPreload: () => void;
  onClose: () => void;
};

/** Everything to do with a file: play it here, or hand it to a player. */
export function FileDialog(props: FileDialogProps): JSX.Element {
  const url = (): string => streamUrl(props.torrent.hash, props.file);
  const name = (): string => baseName(props.file.path);
  const here = (): boolean => playsHere(props.file.path);
  const media = (): boolean => kind(props.file.path) !== "other";
  // Only how it starts: a new file is a new dialog.
  const [playing, setPlaying] = createSignal(untrack(() => props.play && here()));
  const [failed, setFailed] = createSignal(false);
  const preloading = (): boolean => props.torrent.stat === 2;
  let actions: HTMLDivElement | undefined;

  const back = (event: KeyboardEvent): void => {
    if (BACK.has(event.key)) {
      event.preventDefault();
      props.onClose();
    }
  };
  onSettled(() => {
    window.addEventListener("keydown", back);
    return () => window.removeEventListener("keydown", back);
  });

  return (
    <Dialog title={name()} onClose={() => props.onClose()}>
      <Show when={playing()}>
        <Video
          src={url()}
          onError={() => {
            setPlaying(false);
            setFailed(true);
          }}
          onBelow={() => actions && focusable(actions)[0]?.focus()}
        />
        <Show when={kind(props.file.path) === "video"}>
          <p class="note">{t().codecs}</p>
        </Show>
      </Show>
      <ErrorNote text={failed() ? t().failed : ""} />
      <Show when={media() && !here()}>
        <p>{t().unplayable(extension(props.file.path).toUpperCase())}</p>
      </Show>
      <div class="actions" ref={actions}>
        <Show when={here() && !playing()}>
          <Button
            kind="primary"
            icon="play"
            onClick={() => {
              setFailed(false);
              setPlaying(true);
            }}
          >
            {t().watchHere}
          </Button>
        </Show>
        <For each={players(url(), props.file.path, navigator.userAgent)}>
          {(player) => (
            <LinkButton href={player.href} icon="external">
              {player.name === "app" ? t().openInApp : t().openIn(player.name)}
            </LinkButton>
          )}
        </For>
        <CopyButton text={url()}>{t().copyLink}</CopyButton>
        <Show
          when={media()}
          fallback={
            <LinkButton href={url()} icon="download" download={name()}>
              {t().save}
            </LinkButton>
          }
        >
          <LinkButton href={playlistUrl(props.torrent.hash, name(), props.file.id)} icon="list" download={`${name()}.m3u`}>
            {t().fromHere}
          </LinkButton>
          <Button icon="download" busy={preloading()} onClick={() => props.onPreload()}>
            {preloading() ? `${t().preloading} ${percent(preloaded(props.torrent))}` : t().preload}
          </Button>
        </Show>
      </div>
    </Dialog>
  );
}

/** How much of what is asked for is there, from 0 to 1. */
export const preloaded = (torrent: Torrent): number => Math.min(1, (torrent.preloaded_bytes ?? 0) / (torrent.preload_size || 1));
