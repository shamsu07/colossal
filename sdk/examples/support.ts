// Answers customers. It pays money back only if a person agrees, and never twice.
import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, stepCountIs, tool } from "ai";
import { agent, type Context, reasonOf } from "colossal";
import { z } from "zod";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" });

const customer = tool({
  description: "Finds a customer and their orders",
  inputSchema: z.object({ email: z.string() }),
  execute: async ({ email }) => (await fetch(`tool:crm/customers?email=${encodeURIComponent(email)}`)).text(),
});

const refund = ({ ask }: Context) =>
  tool({
    description: "Pays an order back",
    inputSchema: z.object({ order: z.string(), dollars: z.number() }),
    execute: async (payment) => {
      // The turn stays open meanwhile, and costs nothing.
      const answer = await ask({ title: "Pay this back?", ...payment }, "3 days").catch(reasonOf);
      if (answer !== "yes") return `not paid back, since a person had to agree and said: ${JSON.stringify(answer)}`;
      try {
        const response = await fetch("tool:payments/refunds", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(payment),
          colossal: { sending: "once" },
        });
        return response.ok ? "paid back" : `not paid back: ${await response.text()}`;
      } catch (error) {
        if (reasonOf(error) !== "unknown") throw error;
        return "it may be paid back or not. Don't try again: a person has to look.";
      }
    },
  });

export default agent(async (message: string, context) => {
  const talk = context.state.list("talk");
  talk.append({ role: "user", content: message });
  const { text, response } = await generateText({
    model: anthropic("claude-sonnet-5-6"),
    system: "You help the customers of a shop. Look at their orders before you promise anything.",
    messages: talk.all(),
    tools: { customer, refund: refund(context) },
    stopWhen: stepCountIs(20),
  });
  talk.append(...response.messages);
  return text;
});
