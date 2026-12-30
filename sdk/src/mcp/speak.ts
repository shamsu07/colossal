// Speaking to an MCP server over streamable HTTP.
//
// Since 2026-07-28 every request stands for itself. Older servers want a handshake first, and may give out a
// session. Which one a server is shows in how it takes the first request.

const NEWEST = "2026-07-28";
const WITH_HANDSHAKE = "2025-11-25";

/** Only servers that know the newest version say this: headers that don't fit, and something that we can't do. */
const NEW_ERRORS: ReadonlySet<unknown> = new Set([-32020, -32021]);

const about = { name: "colossal", version: "1" };

/** How a server wants to be spoken to. */
export interface Manner {
  version: string;
  session?: string;
}

export interface Ask {
  method: "tools/list" | "tools/call" | "initialize" | "notifications/initialized";
  params: Record<string, unknown>;
  headers?: Record<string, string>;
  signal?: AbortSignal | undefined;
}

interface Failure {
  code: number;
  message: string;
}

/** The server answered, but not with a result. */
class Refused extends Error {
  readonly status: number;
  readonly code: number | undefined;
  constructor(server: string, status: number, said: Failure | undefined, text: string) {
    super(`the MCP server ${server} answered ${status}: ${said?.message ?? text.slice(0, 200)}`);
    this.status = status;
    this.code = said?.code;
  }
}

/** Asks a server whose manner isn't known, and says what it is. */
export async function meet<Result>(server: string, ask: Ask): Promise<[Result, Manner]> {
  const manner = { version: NEWEST };
  try {
    return [await say(server, manner, ask), manner];
  } catch (error) {
    const isFinal = !(error instanceof Refused) || [401, 403].includes(error.status) || NEW_ERRORS.has(error.code);
    if (isFinal || error.status >= 500) throw error;
  }
  const older = await shakeHands(server);
  return [await say(server, older, ask), older];
}

/** Asks a server whose manner is known. If it has forgotten the session, this says which one is next. */
export async function speak<Result>(server: string, manner: Manner, ask: Ask): Promise<[Result, Manner]> {
  try {
    return [await say(server, manner, ask), manner];
  } catch (error) {
    const isForgotten = error instanceof Refused && error.status === 404 && manner.session !== undefined;
    if (!isForgotten) throw error;
  }
  return meet(server, ask);
}

async function shakeHands(server: string): Promise<Manner> {
  const params = { protocolVersion: WITH_HANDSHAKE, capabilities: {}, clientInfo: about };
  const { result, headers } = await post(server, { version: WITH_HANDSHAKE }, { method: "initialize", params });
  const { protocolVersion } = result as { protocolVersion: string };
  const session = headers.get("mcp-session-id");
  const manner = { version: protocolVersion, ...(session === null ? {} : { session }) };
  await post(server, manner, { method: "notifications/initialized", params: {} });
  return manner;
}

async function say<Result>(server: string, manner: Manner, ask: Ask): Promise<Result> {
  return (await post(server, manner, ask)).result as Result;
}

async function post(server: string, { version, session }: Manner, { method, params, headers, signal }: Ask) {
  const isNew = version >= NEWEST;
  const meta = {
    "io.modelcontextprotocol/protocolVersion": version,
    "io.modelcontextprotocol/clientInfo": about,
    "io.modelcontextprotocol/clientCapabilities": {},
  };
  const isNotice = method.startsWith("notifications/");
  // A session takes each id once, and lives longer than a turn.
  const id = isNotice ? undefined : crypto.randomUUID();
  const response = await fetch(`tool:${server}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      "mcp-protocol-version": version,
      ...(isNew ? { "mcp-method": method, ...headers } : {}),
      ...(session === undefined ? {} : { "mcp-session-id": session }),
    },
    body: JSON.stringify({ jsonrpc: "2.0", id, method, params: isNew ? { ...params, _meta: meta } : params }),
    ...(signal ? { signal } : {}),
  });
  const text = await response.text();
  if (isNotice && response.ok) return { result: undefined, headers: response.headers };
  const answer = answerIn(text, id);
  if (!response.ok || !answer || !("result" in answer)) {
    throw new Refused(server, response.status, answer?.error, text);
  }
  return { result: answer.result, headers: response.headers };
}

interface Answer {
  id?: unknown;
  result?: unknown;
  error?: Failure;
}

/** The answer in a text that is JSON, or a stream of events with other messages before it. */
function answerIn(text: string, id: string | undefined): Answer | undefined {
  // An error may come without an id.
  const isIt = (answer: Answer) => answer.id === id || (answer.error !== undefined && answer.id === undefined);
  const datas = text.split(/\r?\n\r?\n/).map((event) =>
    event
      .split(/\r?\n/)
      .filter((line) => line.startsWith("data:"))
      .map((line) => line.slice(5))
      .join("\n"),
  );
  for (const data of [text, ...datas]) {
    try {
      const answer: Answer = JSON.parse(data);
      if (isIt(answer)) return answer;
    } catch {
      // The text is no JSON, or it is an event without a message.
    }
  }
  return undefined;
}
