// The cluster that `tests/server/http/app.rs` has started, and what the tests' agents need of the world.
import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { setTimeout as sleep } from "node:timers/promises";

import { bundle } from "../../src/bundle/index.ts";

const { COLOSSAL_ADDRESS = "", COLOSSAL_KEY = "" } = process.env;
/** Those of the three machines. */
export const address = COLOSSAL_ADDRESS.split(" ");
/** That of the first person, who has every right. */
export const key = COLOSSAL_KEY;

/** Does by hand what isn't for apps, until it is done. */
export async function change(method: "PUT" | "POST", path: string, body: string | object): Promise<unknown> {
  const text = typeof body === "string" ? body : JSON.stringify(body);
  for (let turn = 0; ; turn += 1) {
    const url = `${address[turn % address.length]}${path}`;
    const headers = { authorization: `Bearer ${key}` };
    const signal = AbortSignal.timeout(10_000);
    const response = await fetch(url, { method, headers, body: text, signal }).catch(() => undefined);
    if (response?.ok) return response.json();
    if (response && response.status < 500) assert.fail(`${path}: ${await response.text()}`);
    await sleep(50);
  }
}

/** Puts the agent in a file of the library, whose model is at `model`. */
export async function putProgram(name: string, file: string, model: string, place = "") {
  const { text } = await bundle(new URL(`../../${file}`, import.meta.url).pathname);
  await change("PUT", `/v1/programs/${name}?in=${place}`, text.replaceAll("https://api.anthropic.com", model));
}

/** The words of the model, which says one after the other. */
export const WORDS = "0123456789";

/** Starts a model that writes as Anthropic's do, and a bank that is always content. */
export async function provider(): Promise<{ url: string; close: () => void }> {
  const server = createServer((request, response) => {
    // Whoever asked may be gone.
    response.on("error", () => {});
    request.resume().on("end", () => {
      if (request.url === "/v1/messages") void speak(response);
      else response.end("paid");
    });
  });
  await once(server.listen(0, "127.0.0.1"), "listening");
  const { port } = server.address() as AddressInfo;
  const close = () => {
    server.close();
    server.closeAllConnections();
  };
  return { url: `http://127.0.0.1:${port}`, close };
}

async function speak(response: ServerResponse) {
  const send = (event: { type: string; [field: string]: unknown }) =>
    response.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
  const usage = { input_tokens: 1, output_tokens: 1 };
  const message = { id: "msg_1", type: "message", role: "assistant", model: "claude", content: [], usage };
  response.writeHead(200, { "content-type": "text/event-stream" });
  send({ type: "message_start", message });
  send({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } });
  for (const text of WORDS) {
    send({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text } });
    await sleep(20);
  }
  send({ type: "content_block_stop", index: 0 });
  send({ type: "message_delta", delta: { stop_reason: "end_turn", stop_sequence: null }, usage });
  send({ type: "message_stop" });
  response.end();
}

/** Puts the test's agent and its tools into a boundary. */
export async function furnish(url: string, place = "") {
  const tool = { address: `${url}/`, sending: "repeat", price: { each: "0.01" } };
  await change("PUT", `/v1/tools/claude?in=${place}`, tool);
  await change("PUT", `/v1/tools/bank?in=${place}`, { ...tool, sending: "once", ask_first: true });
  await putProgram("test", "test/cluster/agent.ts", url, place);
}
