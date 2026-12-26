// The tools of MCP servers. A server is one of the agent's tools, so its address and its key stay outside.
import type { State } from "./builtin.ts";
import { faultIn, headersFor, type Schema } from "./mcp/headers.ts";
import { type Manner, meet, speak } from "./mcp/speak.ts";

/** A tool as the AI SDK takes it. Whoever calls a model by hand finds its JSON schema in `inputSchema.jsonSchema`. */
export interface Tool {
  type: "dynamic";
  description?: string;
  inputSchema: InputSchema;
  /** Calls the tool. Brings its text, or what else it returns. Throws what the tool says went wrong. */
  execute(input: unknown, options?: { abortSignal?: AbortSignal | undefined }): Promise<unknown>;
}

/** Tools by the names that a model calls them. */
export type Tools = Record<string, Tool>;

/** A schema as standardschema.dev has it. The server itself checks what it gets. */
export interface InputSchema {
  readonly jsonSchema: Schema;
  readonly "~standard": {
    readonly version: 1;
    readonly vendor: "colossal";
    readonly validate: (value: unknown) => { value: unknown };
    readonly jsonSchema: { readonly input: () => Schema; readonly output: () => Schema };
  };
}

/** A tool as its server describes it. */
interface Described {
  name: string;
  description?: string;
  inputSchema: Schema;
}

/** What the agent's state keeps of a server. */
interface Known {
  /** When to ask for the tools again, in milliseconds since 1970. */
  until: number;
  manner: Manner;
  tools: Described[];
}

/** If the server doesn't say how long its list holds. */
const HOUR = 3_600_000;

const named = new Set<string>();
/** The state of the open turn, if there is one. */
let state: State | undefined;

/**
 * Finds the tools of an MCP server, which the agent has as a tool with this name:
 * `const tools = await mcp("github")`.
 *
 * If you name a server outside of the handlers, as in `mcp("github");`, its tools are among the `tools` that
 * every handler gets. There they begin with the server's name, as in `github_search`.
 */
export function mcp(server: string): PromiseLike<Tools> {
  if (!state) named.add(server);
  return {
    // biome-ignore lint/suspicious/noThenProperty: a program can't call a server while it loads, so this waits for an await
    then: (resolve, reject) => toolsOf(server).then(resolve, reject),
  };
}

/** Begins a turn with this state, and finds the tools of all servers that the program named while it loaded. */
export async function toolsOfAll(turns: State): Promise<Tools> {
  state = turns;
  const found = [...named].map(async (server) => {
    const tools = Object.entries(await toolsOf(server));
    return tools.map(([name, tool]) => [`${server}_${name}`, tool] as const);
  });
  return Object.fromEntries((await Promise.all(found)).flat());
}

const keyOf = (server: string) => `colossal.mcp.${server}`;

async function toolsOf(server: string): Promise<Tools> {
  if (!state) throw new Error(`a program can't ask ${server} for its tools while it loads`);
  const { tools } = await know(server, state);
  // Models allow no other characters in a name.
  return Object.fromEntries(tools.map((tool) => [tool.name.replace(/[^\w-]/g, "_"), offer(server, tool)]));
}

/** What is known of a server, which it is asked for if that is too old. */
async function know(server: string, state: State): Promise<Known> {
  const known = state.get<Known>(keyOf(server));
  if (known && Date.now() < known.until) return known;
  try {
    const news = await list(server, known?.manner);
    state.set(keyOf(server), news);
    return news;
  } catch (error) {
    if (!known) throw error;
    console.warn(`${server} doesn't say which tools it has, so the agent goes on with those that it knows:`, error);
    return known;
  }
}

interface Page {
  tools: Described[];
  nextCursor?: string;
  ttlMs?: number;
}

async function list(server: string, before: Manner | undefined): Promise<Known> {
  const tools: Described[] = [];
  let manner = before;
  let holds = HOUR;
  let cursor: string | undefined;
  do {
    const ask = { method: "tools/list", params: cursor === undefined ? {} : { cursor } } as const;
    const [page, next]: [Page, Manner] = await (manner ? speak<Page>(server, manner, ask) : meet<Page>(server, ask));
    tools.push(...page.tools);
    holds = page.ttlMs ?? HOUR;
    cursor = page.nextCursor;
    manner = next;
  } while (cursor !== undefined);
  return { until: Date.now() + holds, manner, tools: tools.filter((tool) => isUsable(server, tool)).map(shorten) };
}

function isUsable(server: string, { name, inputSchema }: Described): boolean {
  const fault = faultIn(inputSchema);
  if (fault) console.warn(`the tool ${name} of ${server} is left out, since ${fault}`);
  return !fault;
}

/** Without what only a screen shows. */
const shorten = ({ name, description, inputSchema }: Described): Described => ({
  name,
  ...(description === undefined ? {} : { description }),
  inputSchema,
});

function offer(server: string, { name, description, inputSchema }: Described): Tool {
  return {
    type: "dynamic",
    ...(description === undefined ? {} : { description }),
    inputSchema: {
      jsonSchema: inputSchema,
      "~standard": {
        version: 1,
        vendor: "colossal",
        validate: (value) => ({ value }),
        jsonSchema: { input: () => inputSchema, output: () => inputSchema },
      },
    },
    execute: (input, options) => call(server, { name, inputSchema }, input, options?.abortSignal),
  };
}

interface Result {
  resultType?: string;
  content?: { type: string; text?: string }[];
  isError?: boolean;
}

async function call(server: string, tool: Described, input: unknown, signal: AbortSignal | undefined) {
  const { name, inputSchema } = tool;
  const known = state?.get<Known>(keyOf(server));
  if (!known) throw new Error(`${name} belongs to an earlier turn. Ask ${server} for its tools again.`);
  const [result, manner] = await speak<Result>(server, known.manner, {
    method: "tools/call",
    params: { name, arguments: input ?? {} },
    headers: headersFor(name, inputSchema, input),
    signal,
  });
  if (manner !== known.manner) state?.set(keyOf(server), { ...known, manner });
  if (result.resultType === "input_required")
    throw new Error(`${name} asks for more than its input, which no agent can give`);
  const content = result.content ?? [];
  const isText = content.every(({ type }) => type === "text");
  const said = isText ? content.map(({ text }) => text).join("\n") : content;
  if (result.isError) throw new Error(typeof said === "string" ? said : JSON.stringify(said));
  return said;
}
