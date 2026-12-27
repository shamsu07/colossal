// A web page on which people talk to the agent in writer.ts, and see its words while they come.
import { createServer } from "node:http";
import { text } from "node:stream/consumers";
import { connect } from "colossal/client";
import type writer from "./writer.ts";

const { COLOSSAL_ADDRESS = "", COLOSSAL_KEY = "", PORT = "3000" } = process.env;
// The key stays in here. The browser asks this server, which knows who may write to which agent.
const colossal = connect({ address: COLOSSAL_ADDRESS.split(" "), key: COLOSSAL_KEY });

const page = `<!doctype html>
<meta charset="utf-8">
<form><input name="message" autofocus> <button>Send</button></form>
<p style="white-space: pre-wrap"></p>
<script>
  const [form] = document.forms, output = document.querySelector("p");
  form.onsubmit = async (event) => {
    event.preventDefault();
    const response = await fetch("/messages", { method: "POST", body: form.message.value });
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
    for (let rest = ""; ; ) {
      const { value, done } = await reader.read();
      if (done) break;
      const lines = (rest + value).split("\\n");
      rest = lines.pop();
      if (lines.length > 0) output.textContent = JSON.parse(lines.at(-1));
    }
  };
</script>`;

const server = createServer(async (request, response) => {
  if (request.url !== "/messages") {
    response.setHeader("content-type", "text/html").end(page);
    return;
  }
  // Here an app would look at who is signed in.
  const agent = colossal.agent<typeof writer>("anna", { program: "writer" });
  // Whoever closes the page needs no more words. The agent goes on, and keeps the talk.
  const left = new AbortController();
  response.on("close", () => left.abort());
  let shown = "";
  const show = (words: string) => {
    shown = words;
    response.write(`${JSON.stringify(shown)}\n`);
  };
  try {
    for await (const part of agent.stream(await text(request), { signal: left.signal })) {
      if (part.kind === "text") show(shown + part.text);
      if (part.kind === "again") show("");
      if (part.kind === "missed") show(`${shown} … `);
      if (part.kind === "reply") show(part.reply);
    }
  } catch (error) {
    if (!left.signal.aborted) show(`That didn't work: ${error}`);
  }
  response.end();
});
server.listen(Number(PORT), () => console.log("listening at", server.address()));
