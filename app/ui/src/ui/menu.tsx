import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, Show } from "solid-js";
import { focusable, isBack } from "./focus.ts";
import type { IconName } from "./icons.tsx";
import { Icon } from "./icons.tsx";

export type MenuItem = {
  label: string;
  icon?: IconName;
  danger?: boolean;
  disabled?: boolean;
  /** For a choice of one: whether it is this. */
  checked?: boolean;
  onSelect: () => void;
};

type MenuProps = {
  id?: string;
  label: string;
  items: ReadonlyArray<MenuItem>;
  icon?: IconName;
  /** Shown on the button instead of an icon alone. */
  text?: string;
  disabled?: boolean;
};

const GAP = 4;

/** Beside the button, on the side with more room. Fixed, so nothing that scrolls cuts it. */
function place(menu: HTMLElement, button: HTMLElement): void {
  const at = button.getBoundingClientRect();
  const below = window.innerHeight - at.bottom;
  const under = below >= Math.min(menu.scrollHeight + 2 * GAP, at.top);
  menu.style.minWidth = `${at.width}px`;
  menu.style.maxHeight = `${(under ? below : at.top) - 3 * GAP}px`;
  menu.style[under ? "top" : "bottom"] = `${(under ? at.bottom : window.innerHeight - at.top) + GAP}px`;
  const left = at.left + menu.offsetWidth > window.innerWidth - GAP ? at.right - menu.offsetWidth : at.left;
  menu.style.left = `${Math.max(GAP, left)}px`;
}

export function Menu(props: MenuProps): JSX.Element {
  const [open, setOpen] = createSignal(false);
  let box: HTMLDivElement | undefined;
  let button: HTMLButtonElement | undefined;
  let menu: HTMLDivElement | undefined;

  const close = (): void => {
    button?.focus({ preventScroll: true });
    setOpen(false);
  };

  const outside = (event: Event): void => {
    const within = event.type === "pointerdown" ? box : menu;
    if (within && !event.composedPath().includes(within)) {
      setOpen(false);
    }
  };

  createEffect(open, (shown) => {
    if (!shown || !menu || !button) {
      return undefined;
    }
    place(menu, button);
    (menu.querySelector<HTMLElement>("[aria-checked=true]") ?? focusable(menu)[0])?.focus({ preventScroll: true });
    window.addEventListener("resize", outside);
    document.addEventListener("scroll", outside, true);
    document.addEventListener("pointerdown", outside);
    return () => {
      window.removeEventListener("resize", outside);
      document.removeEventListener("scroll", outside, true);
      document.removeEventListener("pointerdown", outside);
    };
  });

  const onKeyDown = (event: KeyboardEvent): void => {
    if (!open() || !menu) {
      return;
    }
    const items = focusable(menu);
    const at = items.findIndex((item) => item.matches(":focus"));
    const next = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: -1 }[event.key];
    if (next !== undefined) {
      items[(next + items.length) % items.length]?.focus();
    } else if (isBack(event) || ["Escape", "Tab", "ArrowLeft", "ArrowRight"].includes(event.key)) {
      close();
    } else {
      return;
    }
    event.preventDefault();
  };

  return (
    <div class="menu" ref={box} onKeyDown={onKeyDown}>
      <button
        ref={button}
        id={props.id}
        type="button"
        class={["button", props.text === undefined ? "quiet square" : "plain choice"]}
        title={props.text === undefined ? props.label : undefined}
        aria-label={props.label}
        aria-haspopup="menu"
        aria-expanded={open() ? "true" : "false"}
        disabled={props.disabled}
        onClick={() => setOpen(!open())}
      >
        <Show when={props.icon ?? (props.text === undefined ? "more" : undefined)}>{(name) => <Icon name={name()} />}</Show>
        <Show when={props.text !== undefined}>
          <span>{props.text}</span>
          <Icon name="down" />
        </Show>
      </button>
      <Show when={open()}>
        <div class="popup" role="menu" aria-label={props.label} ref={menu}>
          {/* The items are made anew with every answer of the server, and must not lose the focus. */}
          <For each={props.items} keyed={(item) => item.label}>
            {(item) => (
              <button
                type="button"
                role={item().checked === undefined ? "menuitem" : "menuitemradio"}
                aria-checked={item().checked === undefined ? undefined : item().checked ? "true" : "false"}
                class={{ bad: item().danger, pictured: Boolean(item().icon) }}
                disabled={item().disabled}
                onClick={() => {
                  close();
                  item().onSelect();
                }}
              >
                <Show when={item().icon ?? (item().checked === undefined ? undefined : "check")}>{(name) => <Icon name={name()} />}</Show>
                {item().label}
              </button>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}
