import { execSync } from "node:child_process";
import { EventEmitter } from "node:events";
import fs, { readdirSync } from "node:fs";
import https from "node:https";
import * as os from "node:os";
import { dirname, join, resolve } from "node:path";
import { nextTick } from "node:process";
import { setTimeout as nodeTimeout } from "node:timers";
import { fileURLToPath } from "node:url";
import { equal, test } from "./test.js";

function thrownBy(use) {
  try {
    use();
  } catch (error) {
    return error;
  }
  throw new Error("nothing was thrown");
}

test("an emitter calls its listeners in order, and hands them itself", () => {
  const emitter = new EventEmitter();
  const heard = [];
  const listener = function (value) {
    heard.push([this === emitter, value]);
  };
  emitter.on("a", listener);
  emitter.prependListener("a", () => heard.push("first"));
  emitter.once("a", () => heard.push("once"));
  equal([emitter.emit("a", 1), emitter.emit("b")], [true, false]);
  emitter.removeListener("a", listener);
  emitter.emit("a", 2);
  equal(heard, ["first", [true, 1], "once", "first"]);
  equal([emitter.listenerCount("a"), emitter.eventNames()], [1, ["a"]]);
  equal(emitter.removeAllListeners().listeners("a"), []);
});

test("an error that nobody listens for is thrown", () => {
  equal(thrownBy(() => new EventEmitter().emit("error", new RangeError("no"))).name, "RangeError");
});

test("what needs an operating system can be imported, and says so when used", () => {
  for (const use of [() => readdirSync("a"), () => fs.readdirSync("a")]) {
    equal(thrownBy(use).message, "an agent has no fs.readdirSync, which needs an operating system");
  }
  equal(thrownBy(() => execSync("ls")).message.includes("child_process.execSync"), true);
});

test("there are no files", () => {
  equal([fs.existsSync("/etc"), thrownBy(() => fs.readFileSync("/etc/hosts")).code], [false, "ENOENT"]);
  equal(join(os.homedir(), ".config", "../a", "./b"), "/a/b");
  equal([resolve("a/../../b"), resolve("/a", "/b", "c"), join("..", "a", ".."), join()], ["/b", "/b/c", "..", "."]);
  equal([dirname(fileURLToPath("file:///a%20b/c.js")), dirname("a"), dirname("/")], ["/a b", ".", "/"]);
});

test("SDKs load that ask about the machine, or derive their own agent for connections", () => {
  equal([os.platform(), os.arch(), os.hostname()], ["colossal", "wasm32", "agent"]);
  class Proxied extends https.Agent {}
  equal(typeof new Proxied(), "object");
});

test("Node's own names work", async () => {
  equal(nodeTimeout, setTimeout);
  const order = [];
  await new Promise((resolve) => {
    nextTick((name) => order.push(name), "tick");
    setImmediate(() => resolve(order.push("immediate")));
  });
  equal(order, ["tick", "immediate"]);
  equal([process.cwd(), process.hrtime.bigint() === BigInt(Date.now()) * 1000000n], ["/", true]);
});
