import { equal, rejects, test } from "./test.js";

test("headers don't care about case, join repeated values and come sorted", () => {
  const headers = new Headers([["B", "1"], ["a", " 2 "], ["b", "3"]]);
  equal([...headers], [["a", "2"], ["b", "1, 3"]]);
  equal([headers.get("B"), headers.has("A"), headers.get("c")], ["1, 3", true, null]);
  headers.delete("B");
  equal([[...headers.keys()], [...headers.values()], [...new Headers(headers).entries()]], [["a"], ["2"], [["a", "2"]]]);
  const seen = [];
  headers.forEach((value, name) => seen.push([name, value]));
  equal(seen, [["a", "2"]]);
});

test("a body can be read once, in any form", async () => {
  equal(await new Response("é").text(), "é");
  equal(await new Response('{"a":1}').json(), { a: 1 });
  equal([...(await new Response("é").bytes())], [195, 169]);
  equal([...new Uint8Array(await new Response(new Uint8Array([1, 2]).subarray(1)).arrayBuffer())], [2]);
  equal(await new Response(new Uint8Array([195, 169]).buffer).text(), "é");
  equal(new Response().body, null);
  const response = new Response("once");
  await response.text();
  equal(response.bodyUsed, true);
  await rejects(response.text(), "TypeError");
});

test("a body streams, and a streamed body can be copied", async () => {
  const upper = new TransformStream({
    transform: (text, controller) => controller.enqueue(text.toUpperCase()),
  });
  const { body } = new Response("abc");
  const shouted = body.pipeThrough(new TextDecoderStream()).pipeThrough(upper).pipeThrough(new TextEncoderStream());
  const response = new Response(shouted, { status: 404 });
  const copy = response.clone();
  equal([await response.text(), await copy.text(), copy.status, copy.ok], ["ABC", "ABC", 404, false]);
  equal(await new Response("text").clone().text(), "text");
});

test("a request takes what it isn't given from another", async () => {
  const first = new Request("https://echo.example/a", { method: "put", body: new URLSearchParams({ a: "1 2" }) });
  const second = new Request(first, { headers: { "x-a": "1" } });
  equal([second.method, second.url, second.headers.get("x-a")], ["PUT", "https://echo.example/a", "1"]);
  equal(first.headers.get("content-type"), "application/x-www-form-urlencoded;charset=UTF-8");
  equal([await second.clone().text(), await second.text()], ["a=1+2", "a=1+2"]);
  equal(await Response.json({ a: 1 }).json(), { a: 1 });
});
