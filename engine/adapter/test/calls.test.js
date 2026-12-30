import { equal, rejects, test } from "./test.js";

test("a request reaches the host whole", async () => {
  const response = await fetch(new URL("/a?b=1", "https://echo.example"), {
    method: "post",
    headers: { "X-Two": "2", Accept: "*/*" },
    body: JSON.stringify({ text: "é" }),
  });
  equal([response.status, response.ok, response.url], [200, true, "https://echo.example/a?b=1"]);
  const { method, url, headers, body } = await response.json();
  equal([method, url], ["POST", "https://echo.example/a?b=1"]);
  equal([headers, body], [[["accept", "*/*"], ["x-two", "2"]], '{"text":"é"}']);
});

test("an address below a tool goes to the host as it is, and what is after a # doesn't", async () => {
  const response = await fetch("tool:echo/customers/42?full=1#top");
  equal([response.url, (await response.json()).url], Array(2).fill("tool:echo/customers/42?full=1"));
});

test("a call that brings no answer rejects as in Node", async () => {
  const error = await rejects(fetch("https://echo.example/lost"), "TypeError");
  equal([error.message, error.cause.message, error.cause.code], ["fetch failed", "nobody is there", "failed"]);
});

test("aborted calls reject at once, and their late answers are ignored", async () => {
  const controller = new AbortController();
  const { signal } = controller;
  const calls = [1, 2, 3, 4, 5, 6].map((id) => fetch(`https://echo.example/${id}`, { signal }));
  await new Promise((resolve) => setTimeout(resolve, 2));
  controller.abort();
  for (const call of calls) await rejects(call, "AbortError");
  await rejects(fetch("https://echo.example/", { signal }), "AbortError");
  await new Promise((resolve) => setTimeout(resolve, 100_000));
});

test("a call can be given a time limit", async () => {
  await rejects(fetch("https://echo.example/", { signal: AbortSignal.timeout(2) }), "TimeoutError");
});

test("bytes that are no text reach the host as they are, and those that are one as text", async () => {
  const send = async (body) => (await fetch("https://echo.example/", { method: "POST", body })).json();
  equal((await send(new Uint8Array([255, 0]))).bytes, "/wA=");
  equal((await send(new TextEncoder().encode("é"))).body, "é");
  equal((await send("half of a \ud83d")).body, "half of a \ufffd");
});
