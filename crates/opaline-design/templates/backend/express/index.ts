// The API server. One route family, in-memory storage, the studio port
// contract — everything an agent needs to extend without inventing.
import express from "express";

const app = express();
app.use(express.json());

app.get("/api/health", (_req, res) => res.json({ ok: true, service: "api" }));

// Example resource — replace or extend with the real domain. Vite proxies
// /api here, so the frontend calls fetch("/api/items") directly.
const items: { id: number; title: string }[] = [
  { id: 1, title: "First entry" },
];
app.get("/api/items", (_req, res) => res.json({ items }));
app.post("/api/items", (req, res) => {
  const body = (req.body ?? {}) as { title?: string };
  const item = { id: items.length + 1, title: body.title ?? "Untitled" };
  items.push(item);
  res.status(201).json(item);
});

const port = Number(process.env.API_PORT) || {{API_PORT}};
app.listen(port, () => {
  console.log(`API listening on http://127.0.0.1:${port}`);
});
