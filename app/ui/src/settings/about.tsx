import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { signedIn, signOut } from "../api.ts";
import { Button } from "../ui/button.tsx";
import { CopyButton } from "../ui/copy-button.tsx";
import { discard } from "./form.ts";
import { Line } from "./rows.tsx";
import { t } from "./text.ts";

const isHere = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

export function About(props: { version: string; onSignOut: () => void }): JSX.Element {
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
          <Button
            icon="signout"
            onClick={() => {
              discard();
              props.onSignOut();
              signOut();
            }}
          >
            {t().signOut}
          </Button>
        </div>
      </Show>
    </>
  );
}
