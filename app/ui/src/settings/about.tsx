import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { signedIn, signOut } from "../api.ts";
import type { Lang } from "../i18n.ts";
import { lang, LANGS, setLang } from "../i18n.ts";
import { setTheme, theme, THEMES } from "../theme.ts";
import { Button } from "../ui/button.tsx";
import { copyText } from "../ui/copy.ts";
import { Select } from "../ui/field.tsx";
import { notify, notifyError } from "../ui/notice.tsx";
import { discard } from "./form.ts";
import { t } from "./text.ts";

const NAMES: Record<Lang, string> = { ru: "Русский", en: "English" };

const isHere = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

async function copyAddress(): Promise<void> {
  if (await copyText(location.origin)) {
    notify(t().copied);
  } else {
    notifyError(t().copyFailed);
  }
}

export function About(props: { version: string | undefined }): JSX.Element {
  return (
    <section aria-labelledby="about">
      <h2 id="about">{t().about}</h2>
      <div class="rows">
        <div class="setting wide">
          <h3>{t().address}</h3>
          <div class="address">
            <code>{location.origin}</code>
            <Button icon="copy" onClick={() => void copyAddress()}>
              {t().copy}
            </Button>
          </div>
          <p class="note">{isHere ? t().addressLocal : t().addressHint}</p>
        </div>
        <div class="setting">
          <Select label={t().language} value={lang()} options={LANGS.map((value) => ({ value, label: NAMES[value] }))} onValue={setLang} />
        </div>
        <div class="setting">
          <Select label={t().theme} value={theme()} options={THEMES.map((value) => ({ value, label: t()[value] }))} onValue={setTheme} />
        </div>
        <Show when={props.version}>
          <p class="setting">
            {t().version} {props.version}
          </p>
        </Show>
        <Show when={signedIn()}>
          <div class="setting">
            <Button
              icon="signout"
              onClick={() => {
                discard();
                signOut();
              }}
            >
              {t().signOut}
            </Button>
          </div>
        </Show>
      </div>
    </section>
  );
}
