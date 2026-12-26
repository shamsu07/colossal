// An agent without a framework that never waits inside a turn: each answer begins a turn of its own, which is
// one short step. All that it knows is in its state, where its last answer is, too.
import { agent, type Context } from "colossal";

const search = {
  name: "search",
  description: "Searches the web",
  input_schema: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
};

/** Asks the model once nothing else is open and there is news for it. */
function goOn({ state, later }: Context) {
  const news = state.list("news");
  if (state.get("open") || news.length === 0) return;
  // Results have to come before what people say.
  const [texts, results] = [true, false].map((isText) => news.all().filter(({ type }) => (type === "text") === isText));
  state.list("talk").append({ role: "user", content: [...(results ?? []), ...(texts ?? [])] });
  news.cut(news.length);
  askModel({ state, later });
}

function askModel({ state, later }: Pick<Context, "state" | "later">) {
  state.set("open", 1);
  const messages = state.list("talk").all();
  later.fetch("model", "https://api.anthropic.com/v1/messages", {
    method: "POST",
    headers: { "content-type": "application/json", "x-api-key": "tool:anthropic", "anthropic-version": "2023-06-01" },
    body: JSON.stringify({ model: "claude-sonnet-5-6", max_tokens: 4096, tools: [search], messages }),
  });
}

export default agent(
  (message: string, context) => {
    context.state.list("news").append({ type: "text", text: message });
    goOn(context);
  },
  async (event, context) => {
    const { state, later } = context;
    if (event.kind === "wake") return askModel(context);
    if (event.kind !== "answer" && event.kind !== "lost") return;
    const isGood = event.kind === "answer" && event.response.ok;
    if (event.name === "model") {
      if (!isGood) return later.wake("ask again", "10 seconds");
      const { content } = await event.response.json();
      state.list("talk").append({ role: "assistant", content });
      const uses = content.filter(({ type }: { type: string }) => type === "tool_use");
      for (const { id, input } of uses) later.fetch(id, `tool:search/?q=${encodeURIComponent(input.query)}`);
      state.set("open", uses.length);
      if (uses.length === 0) state.set("answer", content.at(-1)?.text);
    } else {
      const content = event.kind === "answer" ? await event.response.text() : event.error;
      state.list("news").append({ type: "tool_result", tool_use_id: event.name, content, is_error: !isGood });
      state.set("open", (state.get<number>("open") ?? 1) - 1);
    }
    goOn(context);
  },
);
