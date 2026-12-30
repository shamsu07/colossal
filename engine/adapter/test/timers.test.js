import { equal, test } from "./test.js";

const sleep = (delay) => new Promise((resolve) => setTimeout(resolve, delay));

test("timers run by time, then by age, and the clock moves only with them", async () => {
  const order = [];
  const started = Date.now();
  const all = [30, 10, 20, 10].map((delay, index) =>
    sleep(delay).then(() => order.push([index, Date.now() - started])),
  );
  await Promise.all(all);
  equal(order, [[1, 10], [3, 10], [2, 20], [0, 30]]);
  equal(performance.now(), Date.now() - performance.timeOrigin);
});

test("a timer without a wait runs in the same step, after all jobs", async () => {
  const order = [];
  const started = Date.now();
  await new Promise((resolve) => {
    setTimeout(() => resolve(order.push("timer")), 0);
    Promise.resolve().then(() => Promise.resolve()).then(() => order.push("job"));
  });
  equal([order, Date.now() - started], [["job", "timer"], 0]);
});

test("a timer can be cleared, and an interval goes on until it is", async () => {
  let count = 0;
  const cleared = setTimeout(() => (count += 100), 5).unref();
  clearTimeout(cleared);
  await new Promise((resolve) => {
    const interval = setInterval(
      (step) => {
        count += step;
        if (count === 3) resolve(clearInterval(interval));
      },
      7,
      1,
    );
  });
  await sleep(20);
  equal([count, typeof +cleared], [3, "number"]);
});
