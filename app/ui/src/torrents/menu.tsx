import type { JSX } from "@solidjs/web";
import { dropTorrent, errorMessage, magnetUrl, removeTorrent } from "../api.ts";
import { t as common } from "../text.ts";
import { nameOf } from "../torrent.ts";
import type { Torrent } from "../types.ts";
import { copyAndTell } from "../ui/copy.ts";
import { confirm } from "../ui/dialog.tsx";
import { Menu } from "../ui/menu.tsx";
import { notifyError } from "../ui/notice.tsx";
import { dismiss } from "./listed.ts";
import { t } from "./text.ts";

type TorrentMenuProps = {
  torrent: Torrent;
  onEdit: () => void;
  /** It is closed now, or not there any more. */
  onGone: () => void;
};

export function TorrentMenu(props: TorrentMenuProps): JSX.Element {
  const name = (): string => nameOf(props.torrent);
  const act = async (work: (hash: string) => Promise<void>): Promise<void> => {
    const { hash } = props.torrent;
    try {
      dismiss(hash);
      await work(hash);
    } catch (error) {
      notifyError(errorMessage(error));
      return;
    }
    props.onGone();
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
    <Menu
      label={t().actions(name())}
      items={[
        { label: t().edit, icon: "edit", onSelect: () => props.onEdit() },
        { label: common().copyMagnet, icon: "link", onSelect: () => void copyAndTell(magnetUrl(props.torrent.hash, name())) },
        { label: t().drop, icon: "stop", disabled: props.torrent.stat === 5, onSelect: () => void drop() },
        { label: t().remove, icon: "trash", danger: true, onSelect: () => void remove() },
      ]}
    />
  );
}
