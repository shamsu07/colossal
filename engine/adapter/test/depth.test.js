import { equal, test } from "./test.js";

/// Ways to nest calls without end, or input that nests. Each takes its own path through the engine.
const deep = {
  call: function f() { f(); },
  callback: function f() { [1].map(f); },
  comparison: function f() { [1, 2].sort(f); },
  replacement: function f() { "a".replace(/a/, f); },
  apply: function f() { Reflect.apply(f, null, []); },
  generator: function f() { [...(function* () { f(); yield 1; })()]; },
  getter: () => ({ get x() { return this.x; } }).x,
  proxy: () => new Proxy({}, { get: (_, key, proxy) => proxy[key] }).x,
  construction: () => { class A { constructor() { new A(); } } new A(); },
  toJSON: () => { const value = { toJSON: () => JSON.stringify(value) }; JSON.stringify(value); },
  "JSON.parse": () => JSON.parse("[".repeat(100_000)),
  code: () => (0, eval)("(".repeat(100_000)),
  "regular expression": () => new RegExp("(?:".repeat(100_000)),
};

test("nesting without end is an error that the program can catch", () => {
  const ends = Object.entries(deep).map(([name, nest]) => {
    try {
      nest();
      return `${name}: nothing`;
    } catch (error) {
      return /stack|recursion/.test(error.message) ? "caught" : `${name}: ${error}`;
    }
  });
  equal([...new Set(ends)], ["caught"]);
});
