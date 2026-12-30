import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { signedIn, signOut } from "../api.ts";
import { Button } from "../ui/button.tsx";
import { CopyButton } from "../ui/copy-button.tsx";
import { confirm } from "../ui/dialog.tsx";
import { discard, unsaved } from "./form.ts";
import { Line } from "./rows.tsx";
import { t } from "./text.ts";

const isHere = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

export function About(props: { version: string; onSignOut: () => void }): JSX.Element {
  const leave = async (): Promise<void> => {
    if (unsaved() && !(await confirm({ title: t().leaveEdits, text: t().editsLost, action: t().signOut, danger: true }))) {
      return;
    }
    discard();
    props.onSignOut();
    signOut();
  };
  return (
    <>
      <Line label={t().address} hint={isHere ? t().addressLocal : t().addressHint} long>
        <div class="field act">
          <code>{location.origin}</code>
          <CopyButton text={location.origin}>{t().copy}</CopyButton>
        </div>
      </Line>
      <Line label={t().version}>
        <div class="field">{props.version}</div>
      </Line>
      <Show when={signedIn()}>
        <div class="leave">
          <Button icon="signout" onClick={() => void leave()}>
            {t().signOut}
          </Button>
        </div>
      </Show>
    </>
  );
}
