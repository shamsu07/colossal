import { randomUUID } from "node:crypto";
import { equal, test } from "./test.js";

test("random numbers are spread out", () => {
  const numbers = Array.from({ length: 1000 }, Math.random);
  const mean = numbers.reduce((sum, number) => sum + number, 0) / numbers.length;
  equal([numbers.every((number) => number >= 0 && number < 1), Math.abs(mean - 0.5) < 0.05], [true, true]);
  equal(new Set(numbers).size, 1000);
});

test("ids have the form that everyone expects", () => {
  const id = randomUUID();
  equal(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(id), true);
  equal(id === crypto.randomUUID(), false);
});

test("only the part that was asked for is filled", () => {
  const bytes = new Uint8Array(64);
  crypto.getRandomValues(bytes.subarray(16, 48));
  equal([...bytes.subarray(0, 16), ...bytes.subarray(48)].every((byte) => byte === 0), true);
  equal(bytes.subarray(16, 48).some((byte) => byte !== 0), true);
});
