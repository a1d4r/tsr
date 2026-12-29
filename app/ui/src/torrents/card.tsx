import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { dropTorrent, errorMessage, magnetUrl, removeTorrent } from "../api.ts";
import { size, speed } from "../format.ts";
import { torrentHref } from "../nav.ts";
import { t as common } from "../text.ts";
import { nameOf, stateOf } from "../torrent.ts";
import type { Torrent } from "../types.ts";
import { copyAndTell } from "../ui/copy.ts";
import { confirm } from "../ui/dialog.tsx";
import { Icon } from "../ui/icons.tsx";
import { Menu } from "../ui/menu.tsx";
import { notifyError } from "../ui/notice.tsx";
import { Poster } from "../ui/poster.tsx";
import { categoryName, t } from "./text.ts";

type CardProps = { torrent: Torrent; onEdit: () => void; onChanged: () => void };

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
          <span class="count" title={common().down}>
            <Icon name="download" />
            <span class="unseen">{common().down}</span>
            {speed(props.torrent.download_speed ?? 0)}
          </span>
          <span class="count" title={common().up}>
            <Icon name="upload" />
            <span class="unseen">{common().up}</span>
            {speed(props.torrent.upload_speed ?? 0)}
          </span>
        </Show>
      </div>
      <Menu
        label={t().actions(name())}
        items={[
          { label: t().edit, icon: "edit", onSelect: () => props.onEdit() },
          { label: common().copyMagnet, icon: "link", onSelect: () => void copyAndTell(magnetUrl(props.torrent.hash, name())) },
          { label: t().drop, icon: "stop", disabled: !open(), onSelect: () => void drop() },
          { label: t().remove, icon: "trash", danger: true, onSelect: () => void remove() },
        ]}
      />
    </li>
  );
}
