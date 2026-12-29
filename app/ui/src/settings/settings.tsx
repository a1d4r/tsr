import type { JSX } from "@solidjs/web";
import { flush, Show } from "solid-js";
import { getSettings, isApiError, saveSettings } from "../api.ts";
import { createAction, createPoll } from "../state.ts";
import type { SettingKey, SettingsDocument } from "../types.ts";
import { Button } from "../ui/button.tsx";
import { confirm } from "../ui/dialog.tsx";
import { focusable } from "../ui/focus.ts";
import { Icon } from "../ui/icons.tsx";
import { notify } from "../ui/notice.tsx";
import { ErrorNote, Loaded } from "../ui/status.tsx";
import { About } from "./about.tsx";
import { createForm, discard, edits, setErrors, settle } from "./form.ts";
import { HiddenRow, HostsRow, NumberRow, SwitchRow, TextRow, TrackersRow } from "./rows.tsx";
import { dangers, mistakes } from "./rules.ts";
import "./settings.css";
import { t } from "./text.ts";

function Group(props: { id: string; title: string; children: JSX.Element }): JSX.Element {
  return (
    <section aria-labelledby={props.id}>
      <h2 id={props.id}>{props.title}</h2>
      <div class="rows">{props.children}</div>
    </section>
  );
}

function Banners(props: { document: SettingsDocument }): JSX.Element {
  return (
    <>
      <Show when={!props.document.writable}>
        <div class="banner">
          <Icon name="lock" />
          <div>
            <h2>{t().readOnlyTitle}</h2>
            <p>
              {props.document.reason === "denied" ? t().denied : t().readOnly} <code>{props.document.file}</code>
            </p>
          </div>
        </div>
      </Show>
      <Show when={props.document.restart_needed}>
        <div class="banner warn" role="status">
          <Icon name="alert" />
          <div>
            <h2>{t().restartTitle}</h2>
            <p>{t().restart}</p>
          </div>
        </div>
      </Show>
    </>
  );
}

function Editor(props: { document: SettingsDocument; refresh: () => Promise<void> }): JSX.Element {
  const form = createForm(() => props.document);
  const { busy, error, run } = createAction();
  const count = (): number => Object.keys(form.edits()).length;
  let groups: HTMLDivElement | undefined;

  /** Runs what takes the save buttons away and keeps the place of those who came by keys. */
  const leave = (work: () => void): void => {
    const byKeys = document.activeElement?.matches(":focus-visible");
    const edited = groups?.querySelector(".edited");
    work();
    flush();
    if (byKeys && edited) {
      focusable(edited)[0]?.focus();
    }
  };
  const refuse = (found: Partial<Record<SettingKey, string>>): void => {
    setErrors(found);
    flush();
    const wrong = groups?.querySelector(".note.bad")?.closest(".setting");
    const field = wrong?.querySelector<HTMLElement>("[aria-invalid]") ?? wrong?.querySelector("input");
    field?.focus();
  };
  const save = async (): Promise<void> => {
    const [made, sent] = [edits(), form.edits()];
    const found = mistakes(form.now);
    if (Object.keys(found).length > 0) {
      refuse(found);
      return;
    }
    const warnings = dangers(form.saved, form.now, location.hostname, props.document.memory);
    if (warnings.length > 0 && !(await confirm({ title: t().risky, text: warnings.join(" "), action: t().save, danger: true }))) {
      return;
    }
    await run(async () => {
      try {
        await saveSettings(sent);
      } catch (error) {
        const key = isApiError(error) ? error.key : undefined;
        if (!isApiError(error) || !key || !(key in props.document.settings)) {
          throw error;
        }
        refuse({ [key]: t().refused(error.message) });
        return;
      }
      await props.refresh();
      leave(() => settle(made));
      notify(t().saved);
    });
  };

  return (
    <div class="editor">
      <div class="groups" ref={groups}>
        <Group id="playback" title={t().playback}>
          <div class="stack">
            <NumberRow form={form} name="cache" />
            <NumberRow form={form} name="read_ahead" />
          </div>
          <NumberRow form={form} name="preload" />
        </Group>
        <Group id="network" title={t().network}>
          <NumberRow form={form} name="connections" />
          <NumberRow form={form} name="download_limit" />
          <SwitchRow form={form} name="dht" />
          <SwitchRow form={form} name="pex" />
          <SwitchRow form={form} name="utp" />
          <SwitchRow form={form} name="force_encryption" />
          <TrackersRow form={form} />
        </Group>
        <Group id="sharing" title={t().sharing}>
          <NumberRow form={form} name="upload_limit" />
          <NumberRow form={form} name="disconnect_timeout" />
        </Group>
        <Group id="downloading" title={t().downloading}>
          <TextRow form={form} name="downloads" />
          <TextRow form={form} name="s3_endpoint" />
          <TextRow form={form} name="s3_bucket" />
          <TextRow form={form} name="s3_region" />
          <TextRow form={form} name="s3_prefix" />
          <TextRow form={form} name="s3_access_key" />
          <HiddenRow form={form} name="s3_secret_key" />
        </Group>
        <Group id="access" title={t().access}>
          <TextRow form={form} name="listen" />
          <HiddenRow form={form} name="auth" />
          <SwitchRow form={form} name="no_auth" />
          <HostsRow form={form} />
          <TextRow form={form} name="listen_tls" />
          <TextRow form={form} name="cert" />
          <TextRow form={form} name="key" />
        </Group>
      </div>
      <Show when={count() > 0 && props.document.writable}>
        <div class="saving">
          <strong role="status">{t().changed(count())}</strong>
          <ErrorNote text={error()} />
          <div class="buttons">
            <Button kind="primary" busy={busy()} onClick={() => void save()}>
              {t().save}
            </Button>
            <Button disabled={busy()} onClick={() => leave(discard)}>
              {t().cancel}
            </Button>
          </div>
        </div>
      </Show>
    </div>
  );
}

export function Settings(): JSX.Element {
  // Seldom: only a restart or another window changes them.
  const poll = createPoll(getSettings, { every: 10_000 });
  return (
    <div class="page settings">
      <h1>{t().title}</h1>
      <Loaded poll={poll}>
        {(document) => (
          <>
            <Banners document={document()} />
            <Editor document={document()} refresh={poll.refresh} />
          </>
        )}
      </Loaded>
      <About version={poll.data()?.version} />
    </div>
  );
}
