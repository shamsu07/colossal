import { equal, test } from "./test.js";

test("addresses are taken apart and put together", () => {
  const url = new URL("../b?x=1#top", "https://user@example.com:8443/a/c");
  url.searchParams.append("y", "é &");
  equal([url.host, url.pathname, url.hash], ["example.com:8443", "/b", "#top"]);
  equal(url.href, "https://user@example.com:8443/b?x=1&y=%C3%A9+%26#top");
  equal(URL.canParse("no address"), false);
});

test("a copy shares nothing with what it was made from", () => {
  const value = { list: [new Date(5)], map: new Map([[1, { deep: true }]]) };
  value.self = value;
  const copy = structuredClone(value);
  copy.map.get(1).deep = false;
  equal([copy.self === copy, copy.list[0].getTime(), value.map.get(1).deep], [true, 5, true]);
});
