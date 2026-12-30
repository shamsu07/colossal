import assert from "node:assert/strict";
import { test } from "node:test";

import { reasonOf } from "../src/errors.ts";
import { agentWith } from "./world.ts";

test("the reason is found in the error of fetch and in a question's own", async () => {
  const world = await agentWith(async (_, { ask }) => {
    const errors = [fetch("tool:bank/pay"), ask("sure?")].map((wait) => wait.catch((error: Error) => error));
    return (await Promise.all(errors)).map((error) => [(error as Error).name, reasonOf(error)]);
  });
  world.answer = () => ({ code: "noMoney", error: "it could cost more than is left" });
  world.person = () => ({ code: "timedOut", error: "nothing came" });
  assert.deepEqual((await world.message("")).result, [
    ["TypeError", "noMoney"],
    ["Error", "timedOut"],
  ]);
});

test("the reason is found below what frameworks put around it, and nowhere else", () => {
  const own = Object.assign(new Error("nobody knows"), { code: "unknown" });
  const wrapped = Object.assign(new Error("failed after 3 tries"), {
    lastError: new Error("can't connect", { cause: new TypeError("fetch failed", { cause: own }) }),
  });
  assert.equal(reasonOf(wrapped), "unknown");
  const round = new Error("round");
  round.cause = round;
  const others = [
    round,
    Object.assign(new Error("no file"), { code: "ENOENT" }),
    "unknown",
    undefined,
    { code: "refused" },
  ];
  assert.deepEqual(
    others.map(reasonOf),
    others.map(() => undefined),
  );
});
