import "./base.css";
import "./ui/ui.css";
import "./app.css";
import { render } from "@solidjs/web";
import { App } from "./App.tsx";

// Watched from afar, everything has to be larger, and no media query tells a TV set.
if (/\bTV\b|Tizen|Web0S|AFT[A-Z]|BRAVIA|CrKey/.test(navigator.userAgent)) {
  document.documentElement.dataset.tv = "";
}

const root = document.getElementById("root");
if (root) {
  render(() => <App />, root);
}
