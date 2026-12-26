// Finds out about a question with a helper for each part of it. The helpers run this same program behind a
// wall of their own: they can write to nobody but their maker.
import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, Output, stepCountIs, tool } from "ai";
import { agent, type MessageContext } from "colossal";
import { z } from "zod";

const model = createAnthropic({ apiKey: "tool:anthropic" })("claude-sonnet-5-6");

const search = tool({
  description: "Searches the web",
  inputSchema: z.object({ query: z.string() }),
  execute: async ({ query }) => (await fetch(`tool:search/?q=${encodeURIComponent(query)}`)).text(),
});

/** What a helper does with its part. */
async function findOut(part: string): Promise<string> {
  const prompt = `Find out, and name your sources: ${part}`;
  return (await generateText({ model, prompt, tools: { search }, stopWhen: stepCountIs(10) })).text;
}

async function research(question: string, { helpers, receive }: MessageContext): Promise<string> {
  const { output: parts } = await generateText({
    model,
    output: Output.array({ element: z.string() }),
    prompt: `Split this question into two to five that can be researched apart: ${question}`,
  });
  for (const [index, part] of parts.entries()) helpers.make(`part ${index}`, part);

  const notes: string[] = [];
  for (let open = parts.length; open > 0; ) {
    const news = await receive("10 minutes");
    if (news.from.helper) open -= 1;
    // Whatever people say meanwhile belongs to the question, too.
    notes.push("failed" in news ? `Nothing was found for ${news.from.helper}.` : String(news.message));
  }
  for (const index of parts.keys()) helpers.end(`part ${index}`);

  const prompt = `Answer "${question}" from these notes:\n\n${notes.join("\n\n")}`;
  return (await generateText({ model, prompt })).text;
}

export default agent(async (message: string, context) => {
  const maker = context.from.agent;
  if (!maker) return research(message, context);
  context.send(maker, await findOut(message));
  return undefined;
});
