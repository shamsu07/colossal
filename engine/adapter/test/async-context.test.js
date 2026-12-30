import { AsyncLocalStorage, AsyncResource } from "node:async_hooks";
import { equal, test } from "./test.js";

const storage = new AsyncLocalStorage();
const sleep = (delay) => new Promise((resolve) => setTimeout(resolve, delay));

test("each branch keeps its own store through awaits, timers and calls", async () => {
  const seen = await Promise.all(
    [3, 1, 2].map((id) =>
      storage.run(id, async () => {
        const stores = [storage.getStore()];
        await null;
        stores.push(storage.getStore());
        await sleep(id);
        stores.push(storage.getStore());
        await fetch(`https://echo.example/${id}`);
        stores.push(storage.getStore());
        return stores;
      }),
    ),
  );
  equal(seen, [[3, 3, 3, 3], [1, 1, 1, 1], [2, 2, 2, 2]]);
  equal(storage.getStore(), undefined);
});

test("a callback runs in the context in which then() was called, not in that of the resolver", async () => {
  const { promise, resolve } = Promise.withResolvers();
  const seen = storage.run("then", () => promise.then(() => storage.getStore()));
  storage.run("resolve", () => resolve());
  equal(await seen, "then");
});

test("a timer runs in the context in which it was set", async () => {
  const seen = await new Promise((resolve) => {
    storage.run("set", () => setTimeout(() => resolve(storage.getStore()), 2));
  });
  equal(seen, "set");
});

test("async generators and thenables keep the store of who uses them", async () => {
  async function* numbers() {
    yield storage.getStore();
    await sleep(1);
    yield storage.getStore();
  }
  const seen = await storage.run("mine", async () => {
    const stores = [];
    for await (const store of numbers()) stores.push(store);
    stores.push(await { then: (resolve) => resolve(storage.getStore()) });
    return stores;
  });
  equal(seen, ["mine", "mine", "mine"]);
});

test("stores nest, and two storages don't mix", async () => {
  const other = new AsyncLocalStorage();
  await storage.run("outer", () =>
    other.run("other", async () => {
      await storage.run("inner", async () => {
        await null;
        equal([storage.getStore(), other.getStore()], ["inner", "other"]);
      });
      equal(storage.getStore(), "outer");
      storage.exit(() => equal([storage.getStore(), other.getStore()], [undefined, "other"]));
    }),
  );
});

test("enterWith lasts for the rest of the job and what it causes", async () => {
  await storage.run("before", async () => {
    storage.enterWith("after");
    await null;
    equal(storage.getStore(), "after");
    storage.disable();
    equal(storage.getStore(), undefined);
  });
});

test("bound functions run in the context in which they were bound", () => {
  const read = () => storage.getStore();
  const [bound, snapshot, resource] = storage.run("bound", () => [
    AsyncLocalStorage.bind(read),
    AsyncLocalStorage.snapshot(),
    new AsyncResource("test"),
  ]);
  equal([bound(), snapshot(read), resource.runInAsyncScope(read)], ["bound", "bound", "bound"]);
});
