// The tools that every framework gets: one with a time limit, one that asks twice and cancels the
// loser, and one that takes two steps and shows its clock and its random numbers.
import { z } from "zod";

const text = async (url, init) => (await fetch(url, init)).text();

async function search({ query }) {
  try {
    const url = `https://search.example/?q=${encodeURIComponent(query)}`;
    return await text(url, { signal: AbortSignal.timeout(20_000) });
  } catch (error) {
    return `nothing found: ${error.name}`;
  }
}

async function price({ item }) {
  const controller = new AbortController();
  const { signal } = controller;
  const mirrors = ["east", "west"].map((name) =>
    text(`https://${name}.example/price/${encodeURIComponent(item)}`, { signal }).then((found) => `${name}: ${found}`),
  );
  const first = await Promise.race(mirrors);
  for (const mirror of mirrors) mirror.catch(() => {});
  controller.abort();
  return first;
}

async function note({ title }) {
  const known = await text(`https://notes.example/${encodeURIComponent(title)}`);
  await new Promise((resolve) => setTimeout(resolve, 1_500 * Math.random()));
  const headers = { "idempotency-key": crypto.randomUUID() };
  const body = JSON.stringify({ title, after: known.slice(0, 20), at: new Date() });
  return text("https://notes.example/", { method: "POST", headers, body });
}

export const tools = [
  { name: "search", description: "Searches", schema: z.object({ query: z.string() }), run: search },
  { name: "price", description: "Finds a price", schema: z.object({ item: z.string() }), run: price },
  { name: "note", description: "Keeps a note", schema: z.object({ title: z.string() }), run: note },
];
