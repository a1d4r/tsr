import type { JSX } from "@solidjs/web";
import { createEffect, Match, onSettled, Show, Switch } from "solid-js";
import { locked, online } from "./api.ts";
import { Details } from "./details/details.tsx";
import { lang } from "./i18n.ts";
import { Login } from "./login.tsx";
import { parse, route, SETTINGS, setRoute, torrentHref, TORRENTS } from "./nav.ts";
import { edits } from "./settings/form.ts";
import { Settings } from "./settings/settings.tsx";
import { t } from "./text.ts";
import { AddHost } from "./torrents/add.tsx";
import { Torrents } from "./torrents/torrents.tsx";
import { ConfirmHost } from "./ui/dialog.tsx";
import { walkWithArrows } from "./ui/focus.ts";
import type { IconName } from "./ui/icons.tsx";
import { Icon } from "./ui/icons.tsx";
import { NoticeHost } from "./ui/notice.tsx";

function Section(props: { href: string; icon: IconName; label: string; current: boolean; unsaved?: boolean }): JSX.Element {
  return (
    <a href={props.href} aria-current={props.current ? "page" : undefined}>
      <Icon name={props.icon} />
      {props.label}
      <Show when={props.unsaved}>
        <span class="dot" title={t().unsaved} />
        <span class="unseen">{t().unsaved}</span>
      </Show>
    </a>
  );
}

const openHash = (): string | undefined => {
  const now = route();
  return now.page === "torrent" ? now.hash : undefined;
};

const unsaved = (): boolean => Object.keys(edits()).length > 0;

function leaving(event: BeforeUnloadEvent): void {
  if (unsaved()) {
    event.preventDefault();
  }
}

function moved(): void {
  setRoute(parse(location.hash));
}

export function App(): JSX.Element {
  let main: HTMLElement | undefined;

  onSettled(() => {
    window.addEventListener("hashchange", moved);
    window.addEventListener("beforeunload", leaving);
    window.addEventListener("keydown", walkWithArrows);
    return () => {
      window.removeEventListener("hashchange", moved);
      window.removeEventListener("beforeunload", leaving);
      window.removeEventListener("keydown", walkWithArrows);
    };
  });

  createEffect(lang, (now) => {
    document.documentElement.lang = now;
  });
  createEffect(
    () => (route().page === "settings" ? t().settings : t().torrents),
    (title) => {
      document.title = `${title} · TSR`;
    },
  );
  // The link that was followed is gone with its page. Back in the list, it is there again.
  createEffect(
    route,
    (_, before) => {
      const left = before?.page === "torrent" ? main?.querySelector<HTMLElement>(`a[href="${torrentHref(before.hash)}"]`) : undefined;
      if (left) {
        left.focus();
      } else {
        window.scrollTo(0, 0);
        main?.focus({ preventScroll: true });
      }
    },
    { defer: true },
  );
  createEffect(
    locked,
    () => {
      (main?.querySelector<HTMLElement>("[autofocus]") ?? main)?.focus();
    },
    { defer: true },
  );

  return (
    <>
      <header class="top">
        <a class="brand" href={TORRENTS}>
          <Icon name="play" />
          TSR
        </a>
        <Show when={!locked()}>
          <nav aria-label={t().sections}>
            <Section href={TORRENTS} icon="film" label={t().torrents} current={route().page !== "settings"} />
            <Section href={SETTINGS} icon="settings" label={t().settings} current={route().page === "settings"} unsaved={unsaved()} />
          </nav>
        </Show>
        <span class="offline" role="status">
          <Show when={!online()}>
            <Icon name="alert" />
            <span>{t().offline}</span>
          </Show>
        </span>
      </header>
      <main ref={main} tabindex={-1}>
        <Switch fallback={<Torrents />}>
          <Match when={locked()}>
            <Login />
          </Match>
          <Match when={route().page === "settings"}>
            <Settings />
          </Match>
          <Match when={openHash()} keyed>
            {(hash) => <Details hash={hash} />}
          </Match>
        </Switch>
      </main>
      <AddHost />
      <Show when={!locked()}>
        <ConfirmHost />
      </Show>
      <NoticeHost />
    </>
  );
}
