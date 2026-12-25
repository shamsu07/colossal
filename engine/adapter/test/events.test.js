import { equal, rejects, test } from "./test.js";

test("listeners hear their events in order, once if they ask for it, until they leave", () => {
  const target = new EventTarget();
  const heard = [];
  const leave = new AbortController();
  const listener = { handleEvent: (event) => heard.push(["object", event.detail]) };
  target.addEventListener("a", (event) => heard.push(["once", event.detail]), { once: true });
  target.addEventListener("a", listener);
  target.addEventListener("a", listener);
  target.addEventListener("a", () => heard.push(["left"]), { signal: leave.signal });
  leave.abort();
  target.dispatchEvent(new CustomEvent("a", { detail: 1 }));
  target.dispatchEvent(new CustomEvent("a", { detail: 2 }));
  target.removeEventListener("a", listener);
  target.dispatchEvent(new CustomEvent("a", { detail: 3 }));
  equal(heard, [["once", 1], ["object", 1], ["object", 2]]);
});

test("a listener can prevent what would follow", () => {
  const target = new EventTarget();
  target.addEventListener("a", (event) => event.preventDefault());
  equal(target.dispatchEvent(new Event("a", { cancelable: true })), false);
  equal(target.dispatchEvent(new Event("a")), true);
});

test("a signal aborts once, with its reason", () => {
  const controller = new AbortController();
  const heard = [];
  controller.signal.onabort = () => heard.push("property");
  controller.signal.addEventListener("abort", () => heard.push(controller.signal.reason));
  controller.abort("first");
  controller.abort("second");
  equal([controller.signal.aborted, heard], [true, ["property", "first"]]);
  equal(AbortSignal.abort().reason.name, "AbortError");
});

test("a joined signal follows the first of its signals", async () => {
  const [left, right] = [new AbortController(), new AbortController()];
  const any = AbortSignal.any([left.signal, right.signal]);
  right.abort("right");
  left.abort("left");
  equal([any.aborted, any.reason], [true, "right"]);
  equal(AbortSignal.any([left.signal]).reason, "left");
  await rejects((async () => AbortSignal.abort().throwIfAborted())(), "AbortError");
});
