import type { JSX } from "@solidjs/web";
import { createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import { baseName, errorMessage, playlistUrl, preloadFile, streamUrl } from "../api.ts";
import { stateOf } from "../torrent.ts";
import type { Torrent, TorrentFile } from "../types.ts";
import { Button, LinkButton } from "../ui/button.tsx";
import { CopyButton } from "../ui/copy-button.tsx";
import { Dialog } from "../ui/dialog.tsx";
import { focusable } from "../ui/focus.ts";
import { notify, notifyError } from "../ui/notice.tsx";
import { ErrorNote } from "../ui/status.tsx";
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
  /** The preload has begun, and the torrent tells how far it is. */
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
  /** Why the preload failed; empty when it is done. */
  const [answer, setAnswer] = createSignal<string | undefined>();
  const preloading = (): boolean => props.torrent.stat === 2;
  let actions: HTMLDivElement | undefined;

  let shown = true;
  onCleanup(() => {
    shown = false;
  });
  // Answered here, for a notice would be under the dialog.
  const preload = async (): Promise<void> => {
    const done = t().preloaded(name());
    setAnswer(undefined);
    try {
      const loading = preloadFile(props.torrent.hash, props.file.id);
      props.onPreload();
      await loading;
      if (shown) {
        setAnswer("");
      } else {
        notify(done);
      }
    } catch (error) {
      if (shown) {
        setAnswer(errorMessage(error));
      } else {
        notifyError(errorMessage(error));
      }
    }
  };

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
      <ErrorNote text={answer() ?? ""} />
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
        <For each={players(url(), props.file.path, navigator.userAgent)} keyed={(player) => player.name}>
          {(player) => (
            <LinkButton href={player().href} icon="external">
              {player().name === "app" ? t().openInApp : t().openIn(player().name)}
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
          <Button icon={!preloading() && answer() === "" ? "check" : "download"} busy={preloading()} onClick={() => void preload()}>
            <span aria-live="polite">{preloading() ? stateOf(props.torrent) : answer() === "" ? t().preloadedHere : t().preload}</span>
          </Button>
        </Show>
      </div>
    </Dialog>
  );
}
