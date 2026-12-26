// A made-up model that says what a test tells it to, at Anthropic's address.
import assert from "node:assert/strict";

import type { Answer, Call, World } from "./world.ts";

export const say = (text: string) => ({ type: "text", text });
export const use = (id: string, name: string, input: object) => ({ type: "tool_use", id, name, input });

interface Asked {
  tools?: object[];
  messages: { role: string; content: { type: string; text?: string; content?: unknown }[] }[];
}

/** Whether this call is one to the model, whose key only the kernel knows. */
export function isModel({ url, headers }: Call): boolean {
  if (url !== "https://api.anthropic.com/v1/messages") return false;
  assert.equal(headers.find(([name]) => name === "x-api-key")?.[1], "tool:anthropic");
  return true;
}

const requestOf = (call: Call): Asked => JSON.parse(call.body ?? "");

const message = (...content: object[]): Answer => ({
  headers: { "content-type": "application/json" },
  body: {
    id: "msg_1",
    type: "message",
    role: "assistant",
    model: "claude",
    content,
    stop_reason: content.some((part) => "id" in part) ? "tool_use" : "end_turn",
    stop_sequence: null,
    usage: { input_tokens: 10, output_tokens: 10 },
  },
});

/** A model that says these one after the other. All other calls get `others`. */
export const inTurn =
  (contents: object[][], others: (call: Call) => Answer = () => ({ body: "ok" })) =>
  (call: Call): Answer => {
    if (!isModel(call)) return others(call);
    const content = contents.shift();
    assert(content, "the model is asked too often");
    return message(...content);
  };

/** What the model was asked. */
export const models = (world: World) => world.calls.filter(isModel).map(requestOf);
