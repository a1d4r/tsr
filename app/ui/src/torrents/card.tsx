import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { dropTorrent, errorMessage, magnetUrl, removeTorrent } from "../api.ts";
import { percent, size, speed } from "../format.ts";
import { torrentHref } from "../nav.ts";
import type { Torrent } from "../types.ts";
import { copyText } from "../ui/copy.ts";
import { confirm } from "../ui/dialog.tsx";
import { Icon } from "../ui/icons.tsx";
import { Menu } from "../ui/menu.tsx";
import { notify, notifyError } from "../ui/notice.tsx";
import { nameOf } from "./list.ts";
import { Poster } from "./poster.tsx";
import { categoryName, t } from "./text.ts";

type CardProps = { torrent: Torrent; onEdit: () => void; onChanged: () => void };

function stateOf(torrent: Torrent): string {
  switch (torrent.stat) {
    case 1:
      return t().metadata;
    case 2:
      return t().preload(percent(Math.min(1, (torrent.preloaded_bytes ?? 0) / (torrent.preload_size || 1))));
    case 3:
      return t().working;
    default:
      return t().closed;
  }
}

async function copyMagnet(torrent: Torrent): Promise<void> {
  if (await copyText(magnetUrl(torrent.hash, nameOf(torrent)))) {
    notify(t().copied);
  } else {
    notifyError(t().notCopied);
  }
}

export function Card(props: CardProps): JSX.Element {
  const name = (): string => nameOf(props.torrent);
  const open = (): boolean => props.torrent.stat !== 5;
  const act = async (work: (hash: string) => Promise<void>): Promise<void> => {
    try {
      await work(props.torrent.hash);
    } catch (error) {
      notifyError(errorMessage(error));
    }
    props.onChanged();
  };
  const drop = async (): Promise<void> => {
    if (await confirm({ title: t().dropTitle, text: t().dropText(name()), action: t().drop })) {
      await act(dropTorrent);
    }
  };
  const remove = async (): Promise<void> => {
    if (await confirm({ title: t().removeTitle, text: name(), action: t().remove, danger: true })) {
      await act(removeTorrent);
    }
  };
  return (
    <li class={["card", { open: open() }]}>
      {/* Over the whole card, so that its frame is the frame of the focus. */}
      <a class="cover" href={torrentHref(props.torrent.hash)} aria-label={name()} />
      <Poster src={props.torrent.poster} category={props.torrent.category} />
      <div class="about">
        <h2 title={name()}>{name()}</h2>
        <p class="muted facts">
          <Show when={props.torrent.torrent_size}>{(bytes) => <span>{size(bytes())}</span>}</Show>
          <Show when={props.torrent.category}>{(category) => <span>{categoryName(category())}</span>}</Show>
        </p>
      </div>
      <div class="now">
        <span class="state">{stateOf(props.torrent)}</span>
        <Show when={open()}>
          <span class="count" title={t().peers}>
            <Icon name="peers" />
            <span class="unseen">{t().peers}</span>
            {props.torrent.active_peers ?? 0}/{props.torrent.total_peers ?? 0}
          </span>
          <span class="count" title={t().down}>
            <Icon name="download" />
            <span class="unseen">{t().down}</span>
            {speed(props.torrent.download_speed ?? 0)}
          </span>
          <span class="count" title={t().up}>
            <Icon name="upload" />
            <span class="unseen">{t().up}</span>
            {speed(props.torrent.upload_speed ?? 0)}
          </span>
        </Show>
      </div>
      <Menu
        label={t().actions(name())}
        items={[
          { label: t().edit, icon: "edit", onSelect: () => props.onEdit() },
          { label: t().copyMagnet, icon: "link", onSelect: () => void copyMagnet(props.torrent) },
          { label: t().drop, icon: "stop", disabled: !open(), onSelect: () => void drop() },
          { label: t().remove, icon: "trash", danger: true, onSelect: () => void remove() },
        ]}
      />
    </li>
  );
}
