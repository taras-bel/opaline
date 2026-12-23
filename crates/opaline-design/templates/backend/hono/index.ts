// The API server. One route family, in-memory storage, the studio port
// contract — everything an agent needs to extend without inventing.
import { Hono } from "hono";
import { cors } from "hono/cors";
import { serve } from "@hono/node-server";

const app = new Hono();
app.use("/*", cors());

app.get("/api/health", (c) => c.json({ ok: true, service: "api" }));

// Example resource — replace or extend with the real domain. Vite proxies
// /api here, so the frontend calls fetch("/api/items") directly.
const items: { id: number; title: string }[] = [
  { id: 1, title: "First entry" },
];
app.get("/api/items", (c) => c.json({ items }));
app.post("/api/items", async (c) => {
  const body = await c.req.json<{ title?: string }>().catch(() => ({}));
  const item = { id: items.length + 1, title: body.title ?? "Untitled" };
  items.push(item);
  return c.json(item, 201);
});

const port = Number(process.env.API_PORT) || {{API_PORT}};
serve({ fetch: app.fetch, port }, (info) => {
  console.log(`API listening on http://127.0.0.1:${info.port}`);
});
