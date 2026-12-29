import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, For, onSettled, Show } from "solid-js";
import { errorMessage, listTorrents, removeTorrent } from "../api.ts";
import { createPoll } from "../state.ts";
import { keep, recall } from "../storage.ts";
import type { Torrent } from "../types.ts";
import { Button, IconButton } from "../ui/button.tsx";
import { confirm } from "../ui/dialog.tsx";
import { Select, TextField } from "../ui/field.tsx";
import { Menu } from "../ui/menu.tsx";
import { notify, notifyError } from "../ui/notice.tsx";
import { Empty, Loaded, Progress } from "../ui/status.tsx";
import { AddDialog } from "./add.tsx";
import { Card } from "./card.tsx";
import { EditDialog } from "./edit.tsx";
import type { Sort } from "./list.ts";
import { pick, SORTS } from "./list.ts";
import { categoryName, t } from "./text.ts";
import "./torrents.css";

const SORT_KEY = "tsr-sort";
const VIEW_KEY = "tsr-view";

// Outlive the section: back from a torrent, the list is as it was left.
let last: Array<Torrent> | undefined;
const [search, setSearch] = createSignal("");
const [category, setCategory] = createSignal<string | undefined>();
const [sort, setSort] = createSignal<Sort>(SORTS.find((known) => known === recall(SORT_KEY)) ?? "added");
const [rows, setRows] = createSignal(recall(VIEW_KEY) === "rows");

async function load(): Promise<Array<Torrent>> {
  last = await listTorrents();
  return last;
}

function chooseSort(next: Sort): void {
  setSort(next);
  keep(SORT_KEY, next);
}

function chooseView(next: "grid" | "rows"): void {
  setRows(next === "rows");
  keep(VIEW_KEY, next);
}

function showAll(): void {
  setSearch("");
  setCategory(undefined);
}

const hasFiles = (event: DragEvent): boolean => event.dataTransfer?.types.includes("Files") ?? false;

export function Torrents(): JSX.Element {
  const poll = createPoll(load, { initial: last });
  const { data, refresh } = poll;
  const [adding, setAdding] = createSignal(false);
  const [files, setFiles] = createSignal<ReadonlyArray<File>>([]);
  const [editing, setEditing] = createSignal<Torrent | undefined>();
  const [dragged, setDragged] = createSignal(false);
  const [removed, setRemoved] = createSignal<number | undefined>();

  const all = (): Array<Torrent> => data() ?? [];
  const categories = createMemo(() => [...new Set(all().map((torrent) => torrent.category))].sort());
  // The last torrent of the category may be gone.
  const chosen = (): string | undefined => categories().find((known) => known === category());
  const found = createMemo(() => pick(all(), { search: search(), category: chosen(), sort: sort() }));

  // In another dialog a file has no place.
  const welcome = (): boolean => adding() || !document.querySelector("dialog[open]");
  const over = (event: DragEvent): void => {
    if (hasFiles(event)) {
      event.preventDefault();
      setDragged(welcome());
    }
  };
  const leave = (event: DragEvent): void => {
    if (!event.relatedTarget) {
      setDragged(false);
    }
  };
  const drop = (event: DragEvent): void => {
    if (!hasFiles(event)) {
      return;
    }
    event.preventDefault();
    setDragged(false);
    if (welcome()) {
      const dropped = [...(event.dataTransfer?.files ?? [])];
      setFiles((before) => [...before, ...dropped]);
      setAdding(true);
    }
  };
  onSettled(() => {
    window.addEventListener("dragover", over);
    window.addEventListener("dragleave", leave);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", over);
      window.removeEventListener("dragleave", leave);
      window.removeEventListener("drop", drop);
    };
  });

  const stopAdding = (): void => {
    setAdding(false);
    setFiles([]);
  };

  const removeAll = async (): Promise<void> => {
    const hashes = all().map((torrent) => torrent.hash);
    const question = { title: t().removeAllTitle(hashes.length), text: t().removeAllText, action: t().removeAll, danger: true };
    if (!(await confirm(question))) {
      return;
    }
    try {
      for (const [at, hash] of hashes.entries()) {
        setRemoved(at / hashes.length);
        await removeTorrent(hash);
      }
      notify(t().removedAll);
    } catch (error) {
      notifyError(errorMessage(error));
    }
    setRemoved(undefined);
    await refresh();
  };

  return (
    <div class="page torrents">
      <header class="head">
        <h1>
          {t().title}
          <Show when={all().length > 0}>
            <span class="muted">{all().length}</span>
          </Show>
        </h1>
        <Show when={all().length > 0}>
          <Button kind="primary" icon="add" onClick={() => setAdding(true)}>
            {t().add}
          </Button>
          <Menu
            label={t().listActions}
            disabled={removed() !== undefined}
            items={[{ label: t().removeAll, icon: "trash", danger: true, onSelect: () => void removeAll() }]}
          />
        </Show>
      </header>
      <Show when={removed() !== undefined}>
        <Progress value={removed() ?? 0} label={t().removing} />
      </Show>
      <Loaded poll={poll}>
        {() => (
          <Show
            when={all().length > 0}
            fallback={
              <Empty icon="film" title={t().emptyTitle}>
                <p>{t().emptyText}</p>
                <Button kind="primary" icon="add" onClick={() => setAdding(true)}>
                  {t().emptyAction}
                </Button>
              </Empty>
            }
          >
            <div class="tools">
              <TextField label={t().search} bare type="search" placeholder={t().search} value={search()} onValue={setSearch} />
              <div class="views">
                <IconButton icon="film" label={t().grid} pressed={!rows()} onClick={() => chooseView("grid")} />
                <IconButton icon="list" label={t().rows} pressed={rows()} onClick={() => chooseView("rows")} />
              </div>
              <Select
                label={t().category}
                bare
                // Marked, since a category may have any name or none.
                value={chosen() === undefined ? "any" : `=${chosen()}`}
                options={[
                  { value: "any", label: t().anyCategory },
                  ...categories().map((known) => ({ value: `=${known}`, label: categoryName(known) })),
                ]}
                onValue={(value) => setCategory(value === "any" ? undefined : value.slice(1))}
              />
              <Select
                label={t().sort}
                bare
                value={sort()}
                options={SORTS.map((value) => ({ value, label: t()[value] }))}
                onValue={chooseSort}
              />
            </div>
            <Show
              when={found().length > 0}
              fallback={
                <Empty icon="search" title={t().nothingTitle}>
                  <Button onClick={showAll}>{t().showAll}</Button>
                </Empty>
              }
            >
              <ul class={rows() ? "cards rows" : "cards grid"}>
                <For each={found()} keyed={(torrent) => torrent.hash}>
                  {(torrent) => <Card torrent={torrent()} onEdit={() => setEditing(torrent())} onChanged={() => void refresh()} />}
                </For>
              </ul>
            </Show>
          </Show>
        )}
      </Loaded>
      <Show when={adding()}>
        <AddDialog
          files={files()}
          onFiles={setFiles}
          known={(hash) => all().some((torrent) => torrent.hash === hash)}
          onAdded={() => void refresh()}
          onClose={stopAdding}
        />
      </Show>
      <Show when={editing()} keyed>
        {(torrent) => (
          <EditDialog
            torrent={torrent}
            onClose={() => setEditing(undefined)}
            onSaved={() => {
              setEditing(undefined);
              void refresh();
            }}
          />
        )}
      </Show>
      <Show when={dragged() && !adding()}>
        <div class="drop-here">
          <p>{t().dropHere}</p>
        </div>
      </Show>
    </div>
  );
}
