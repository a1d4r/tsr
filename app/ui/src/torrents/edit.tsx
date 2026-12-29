import type { JSX } from "@solidjs/web";
import { createSignal } from "solid-js";
import { editTorrent } from "../api.ts";
import { createAction } from "../state.ts";
import type { Details as Description, Torrent } from "../types.ts";
import { Button } from "../ui/button.tsx";
import { Dialog } from "../ui/dialog.tsx";
import { ErrorNote } from "../ui/status.tsx";
import { DescriptionFields, trimmed } from "./fields.tsx";
import { t } from "./text.ts";

/** `torrent` is the one to begin with; what the list learns later does not touch the fields. */
export function EditDialog(props: { torrent: Torrent; onClose: () => void; onSaved: () => void }): JSX.Element {
  const { hash, title, category, poster, name } = props.torrent;
  const [value, setValue] = createSignal<Description>({ title, category, poster });
  const { busy, error, run } = createAction();
  const save = async (): Promise<void> => {
    if (await run(() => editTorrent(hash, trimmed(value())))) {
      props.onSaved();
    }
  };
  return (
    <Dialog title={t().editTitle} onClose={() => props.onClose()}>
      <form
        class="torrent-form"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <DescriptionFields value={value()} onValue={setValue} placeholder={name} />
        <ErrorNote text={error()} />
        <div class="buttons">
          <Button type="submit" kind="primary" busy={busy()}>
            {t().saveChanges}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
