// Reading a stream of events, as a cluster writes it.

export interface ServerEvent {
  name: string;
  data: unknown;
}

/** The events that arrive whole. `hear` is told of whatever comes, also of the sign that nothing is new. */
export async function* eventsOf(body: ReadableStream<Uint8Array>, hear: () => void): AsyncGenerator<ServerEvent> {
  const decoder = new TextDecoder();
  let text = "";
  for await (const bytes of body) {
    hear();
    text += decoder.decode(bytes, { stream: true });
    const events = text.split("\n\n");
    text = events.pop() ?? "";
    for (const event of events) {
      const [, name, data] = /^event: ([^\n]+)\ndata: ([^\n]+)$/.exec(event) ?? [];
      if (name && data) yield { name, data: JSON.parse(data) };
    }
  }
}
