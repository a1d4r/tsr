import cloudflare from "@cloudflare/oxlint-config";
import { defineConfig } from "oxlint";

export default defineConfig({
  extends: [cloudflare],
  env: cloudflare.env,
  ignorePatterns: [...cloudflare.ignorePatterns, "dist/**"],
  rules: {
    "typescript/consistent-type-definitions": ["error", "type"],
    // This UI uses SolidJS 2 rather than React: HTML attributes are lowercase
    // (`class`, `readonly`, `colspan`, `tabindex`) and component functions run once.
    "react/no-unknown-property": "off",
    "react/immutability": "off",
    "react/refs": "off",
    "react/purity": "off",
    "react/rules-of-hooks": "off",
    // Each spread takes the runtime for all of them along.
    "react/jsx-props-no-spreading": "error",
    // Browsers of TV sets are older than these.
    "unicorn/prefer-at": "off",
    "unicorn/prefer-string-replace-all": "off",
  },
});
