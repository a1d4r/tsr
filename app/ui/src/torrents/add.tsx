import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { addTorrent, errorMessage, uploadTorrent } from "../api.ts";
import { size } from "../format.ts";
import type { Details as Description, Torrent } from "../types.ts";
import { Button, IconButton } from "../ui/button.tsx";
import { Dialog } from "../ui/dialog.tsx";
import { Switch, TextArea } from "../ui/field.tsx";
import { notify, notifyError } from "../ui/notice.tsx";
import { Progress } from "../ui/status.tsx";
import { DescriptionFields, trimmed } from "./fields.tsx";
import { isLink, readLinks } from "./list.ts";
import { t } from "./text.ts";

const AT_ONCE = 3;

type Problem = { label: string; text: string };

type AddProps = {
  files: ReadonlyArray<File>;
  onFiles: (files: ReadonlyArray<File>) => void;
  /** Whether a torrent is in the list already. */
  known: (hash: string) => boolean;
  onAdded: () => void;
  onClose: () => void;
};

function send(source: string | File, details: Description, save: boolean): Promise<Torrent> {
  if (typeof source === "string") {
    return isLink(source) ? addTorrent(source, details, save) : Promise.reject(new Error(t().notLink));
  }
  // Not sent at all: it may be the film itself.
  return /\.torrent$/i.test(source.name) ? uploadTorrent(source, details, save) : Promise.reject(new Error(t().notFile));
}

/** Adds links and files at once. What fails stays in the form with its reason, to be mended and tried again. */
export function AddDialog(props: AddProps): JSX.Element {
  const [text, setText] = createSignal("");
  const [value, setValue] = createSignal<Description>({ title: "", category: "", poster: "" });
  const [save, setSave] = createSignal(true);
  const [problems, setProblems] = createSignal<ReadonlyArray<Problem>>([]);
  const [missing, setMissing] = createSignal(false);
  const [progress, setProgress] = createSignal<{ done: number; all: number } | undefined>();
  let picker: HTMLInputElement | undefined;
  let report: HTMLDivElement | undefined;
  let running = false;
  let shown = true;
  onCleanup(() => {
    shown = false;
  });

  // It makes the form longer, and may end up below the window.
  createEffect(problems, () => report?.scrollIntoView({ block: "nearest" }));

  const sources = (): Array<string | File> => [...readLinks(text()), ...props.files];
  const busy = (): boolean => progress() !== undefined;

  const add = async (): Promise<void> => {
    const all = sources();
    if (running) {
      return;
    }
    setMissing(all.length === 0);
    if (all.length === 0) {
      return;
    }
    running = true;
    setProblems([]);
    setProgress({ done: 0, all: all.length });
    const details = all.length === 1 ? trimmed(value()) : { title: "", poster: "", category: value().category };
    const saved = save();
    const failed = new Map<string | File, string>();
    let done = 0;
    let old = 0;
    const queue = [...all];
    const work = async (): Promise<void> => {
      for (let source = queue.shift(); source !== undefined; source = queue.shift()) {
        try {
          const { hash } = await send(source, details, saved);
          old += props.known(hash) ? 1 : 0;
        } catch (error) {
          failed.set(source, errorMessage(error));
        }
        done += 1;
        setProgress({ done, all: all.length });
      }
    };
    await Promise.all(Array.from({ length: AT_ONCE }, work));
    running = false;
    setProgress(undefined);

    const added = all.length - failed.size;
    if (added > 0) {
      notify(all.length === 1 && old === 1 ? t().already : t().addedCount(added));
      props.onAdded();
    }
    const left = all.filter((source) => failed.has(source));
    const reasons = left.map((source) => ({ label: typeof source === "string" ? source : source.name, text: failed.get(source) ?? "" }));
    if (!shown) {
      if (reasons.length > 0) {
        notifyError(reasons.map((reason) => `${reason.label}: ${reason.text}`).join("\n"));
      }
    } else if (left.length === 0) {
      props.onClose();
    } else {
      setProblems(reasons);
      setText(left.filter((source) => typeof source === "string").join("\n"));
      props.onFiles(left.filter((source) => typeof source !== "string"));
    }
  };

  return (
    <Dialog title={t().addTitle} onClose={() => props.onClose()}>
      <form
        class="torrent-form"
        onSubmit={(event) => {
          event.preventDefault();
          void add();
        }}
      >
        <TextArea
          label={t().links}
          hint={t().linksHint}
          error={missing() && sources().length === 0 ? t().needSource : undefined}
          placeholder="magnet:?xt=urn:btih:…"
          value={text()}
          onValue={setText}
          disabled={busy()}
          autofocus
        />
        <div class="pick">
          <Button icon="file" disabled={busy()} onClick={() => picker?.click()}>
            {t().chooseFiles}
          </Button>
          <span class="muted">{t().orDrop}</span>
          <input
            ref={picker}
            type="file"
            hidden
            multiple
            accept=".torrent,application/x-bittorrent"
            aria-label={t().chooseFiles}
            onChange={(event) => {
              props.onFiles([...props.files, ...(event.currentTarget.files ?? [])]);
              // Else the same file could not be chosen again.
              event.currentTarget.value = "";
            }}
          />
        </div>
        <Show when={props.files.length > 0}>
          <ul class="files" aria-label={t().files}>
            <For each={props.files}>
              {(file) => (
                <li>
                  <span>{file.name}</span>
                  <span class="muted">{size(file.size)}</span>
                  <IconButton
                    icon="close"
                    label={t().removeFile(file.name)}
                    disabled={busy()}
                    onClick={() => props.onFiles(props.files.filter((other) => other !== file))}
                  />
                </li>
              )}
            </For>
          </ul>
        </Show>
        <DescriptionFields value={value()} onValue={setValue} many={sources().length > 1} disabled={busy()} />
        <Switch label={t().save} hint={t().saveHint} checked={save()} onChange={setSave} disabled={busy()} />
        <Show when={problems().length > 0}>
          <div class="problems" role="alert" ref={report}>
            <strong>{t().failedCount(problems().length)}</strong>
            <ul>
              <For each={problems()}>
                {(problem) => (
                  <li>
                    <span class="source">{problem.label}</span>
                    <span class="bad">{problem.text}</span>
                  </li>
                )}
              </For>
            </ul>
          </div>
        </Show>
        <Show when={progress()}>
          {(now) => (
            <div class="adding">
              <span role="status">{t().adding(now().done, now().all)}</span>
              <Progress value={now().done / now().all} label={t().addTitle} />
            </div>
          )}
        </Show>
        <div class="buttons">
          <Button type="submit" kind="primary" busy={busy()}>
            {t().add}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
