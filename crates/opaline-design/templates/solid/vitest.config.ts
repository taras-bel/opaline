import solid from "vite-plugin-solid";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [solid()],
  // solid-js ships a server build that throws on DOM APIs — the test run
  // must resolve the browser/development conditionals. BOTH levels matter:
  // vite's resolve for the graph, ssr.resolve for vitest's own transform
  // pipeline of src files (the one that actually picks solid-js/web).
  resolve: {
    conditions: ["development", "browser"],
  },
  ssr: {
    resolve: {
      conditions: ["development", "browser"],
    },
  },
  test: {
    environment: "jsdom",
  },
});
