import { defineConfig } from "vite";
import { renderKeypadHtml } from "./src/keypad";

export default defineConfig({
  base: process.env.VITE_BASE ?? "./",
  plugins: [
    {
      name: "prerender-keypad",
      transformIndexHtml(html) {
        const { upper, lower } = renderKeypadHtml();
        return html
          .replace(
            '<div class="keypad-upper" id="keypad-upper"></div>',
            `<div class="keypad-upper" id="keypad-upper">${upper}</div>`,
          )
          .replace(
            '<div class="keypad-lower" id="keypad-lower"></div>',
            `<div class="keypad-lower" id="keypad-lower">${lower}</div>`,
          );
      },
    },
  ],
  server: {
    port: 5173,
    fs: {
      allow: [".."],
    },
  },
  worker: {
    format: "es",
  },
  build: {
    target: "es2022",
  },
});
