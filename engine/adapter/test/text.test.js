import { equal, rejects, test } from "./test.js";

const TEXT = "aé€😀";

test("text becomes UTF-8 and comes back", () => {
  const bytes = new TextEncoder().encode(TEXT);
  equal([...bytes], [97, 195, 169, 226, 130, 172, 240, 159, 152, 128]);
  equal(new TextDecoder().decode(bytes), TEXT);
  equal(new TextDecoder("UTF8").decode(bytes.buffer), TEXT);
  equal(new TextDecoder().decode(new TextEncoder().encode("\ud800a")), "\ufffda");
});

test("a character may be cut anywhere between two pieces", () => {
  const bytes = new TextEncoder().encode(TEXT);
  for (let at = 0; at <= bytes.length; at++) {
    const decoder = new TextDecoder();
    const pieces = [bytes.subarray(0, at), bytes.subarray(at)].map((piece) => decoder.decode(piece, { stream: true }));
    equal(pieces.join("") + decoder.decode(), TEXT);
  }
});

test("only the first byte order mark goes", () => {
  const decoder = new TextDecoder();
  const mark = [0xef, 0xbb, 0xbf];
  equal(decoder.decode(new Uint8Array([...mark, ...mark, 97]), { stream: true }), "\ufeffa");
  equal(decoder.decode(new Uint8Array(mark)), "\ufeff");
  equal(decoder.decode(new Uint8Array(mark)), "");
});

test("bytes that aren't UTF-8 are replaced, or refused if asked", async () => {
  const wrong = new Uint8Array([97, 255, 98]);
  equal(new TextDecoder().decode(wrong), "a\ufffdb");
  const fatal = new TextDecoder("utf-8", { fatal: true });
  await rejects((async () => fatal.decode(wrong))(), "TypeError");
  equal(fatal.decode(new TextEncoder().encode("\ufffd")), "\ufffd");
  await rejects((async () => new TextDecoder("latin1"))(), "RangeError");
});
