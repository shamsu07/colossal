// Headers, Request and Response.
import { join, textOf } from "./text.js";
import "./abort.js";
import "./url.js";

class Headers {
  #values = new Map();
  constructor(init) {
    for (const [name, value] of init?.[Symbol.iterator] ? init : Object.entries(init ?? {})) this.append(name, value);
  }
  append(name, value) {
    const known = this.get(name);
    this.set(name, known === null ? value : `${known}, ${value}`);
  }
  set(name, value) {
    this.#values.set(String(name).toLowerCase(), String(value).trim());
  }
  get(name) {
    return this.#values.get(String(name).toLowerCase()) ?? null;
  }
  has(name) {
    return this.#values.has(String(name).toLowerCase());
  }
  delete(name) {
    this.#values.delete(String(name).toLowerCase());
  }
  forEach(callback, self) {
    for (const [name, value] of this) callback.call(self, value, name, this);
  }
  *keys() {
    for (const [name] of this) yield name;
  }
  *values() {
    for (const [, value] of this) yield value;
  }
  entries() {
    return this[Symbol.iterator]();
  }
  *[Symbol.iterator]() {
    yield* [...this.#values].sort(([left], [right]) => (left < right ? -1 : 1));
  }
}

/// What requests and responses have in common. Text stays text until someone wants bytes.
class Body {
  #content;
  #stream;
  constructor(content, headers) {
    if (content instanceof URLSearchParams) {
      if (!headers.has("content-type")) {
        headers.set("content-type", "application/x-www-form-urlencoded;charset=UTF-8");
      }
      content = String(content);
    }
    if (content instanceof ReadableStream) this.#stream = content;
    else if (content instanceof ArrayBuffer) this.#content = new Uint8Array(content);
    else if (ArrayBuffer.isView(content)) this.#content = content;
    else if (content !== undefined && content !== null) this.#content = String(content).toWellFormed();
  }
  get body() {
    if (!this.#stream && this.#content !== undefined) {
      const bytes = typeof this.#content === "string" ? new TextEncoder().encode(this.#content) : this.#content;
      this.#stream = new ReadableStream({
        start(controller) {
          if (bytes.length) controller.enqueue(bytes);
          controller.close();
        },
      });
    }
    return this.#stream ?? null;
  }
  get bodyUsed() {
    return this.#isUsed || (this.#stream?.locked ?? false);
  }
  #isUsed = false;
  async #take() {
    if (this.bodyUsed) throw new TypeError("the body was already read");
    this.#isUsed = true;
    if (!this.#stream) return this.#content ?? "";
    const chunks = [];
    for await (const chunk of this.#stream) chunks.push(chunk);
    return join(chunks);
  }
  async text() {
    const content = await this.#take();
    return typeof content === "string" ? content : new TextDecoder().decode(content);
  }
  async json() {
    return JSON.parse(await this.text());
  }
  async bytes() {
    const content = await this.#take();
    return typeof content === "string" ? new TextEncoder().encode(content) : content;
  }
  async arrayBuffer() {
    const bytes = await this.bytes();
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  }
  /// As calls hold it: a text, or in base64 the bytes that are none.
  async content() {
    const content = await this.#take();
    const body = typeof content === "string" ? content : textOf(content);
    return body === undefined ? { bytes: content.toBase64() } : { body };
  }
  /// Splits the body in two, one for the copy.
  copyBody() {
    if (this.bodyUsed) throw new TypeError("the body was already read");
    if (!this.#stream) return this.#content;
    const [mine, other] = this.#stream.tee();
    this.#stream = mine;
    return other;
  }
}

class Request extends Body {
  constructor(input, init = {}) {
    const from = input instanceof Request ? input : undefined;
    const headers = new Headers(init.headers ?? from?.headers);
    super(init.body ?? from?.copyBody(), headers);
    this.url = from ? from.url : new URL(input).href;
    this.method = (init.method ?? from?.method ?? "GET").toUpperCase();
    this.headers = headers;
    this.signal = init.signal ?? from?.signal ?? new AbortController().signal;
  }
  clone() {
    return new Request(this);
  }
}

class Response extends Body {
  constructor(body, { status = 200, statusText = "", headers, url = "" } = {}) {
    const own = new Headers(headers);
    super(body, own);
    this.status = status;
    this.statusText = statusText;
    this.headers = own;
    this.ok = status >= 200 && status < 300;
    this.redirected = false;
    this.type = "default";
    this.url = url;
  }
  clone() {
    return new Response(this.copyBody(), this);
  }
  static json(value, init = {}) {
    const headers = new Headers(init.headers);
    if (!headers.has("content-type")) headers.set("content-type", "application/json");
    return new Response(JSON.stringify(value), { ...init, headers });
  }
}

/// Code asks whether a body is one of these. An agent can't make one, since all that it sends is text.
class FormData {
  constructor() {
    throw new Error("an agent can't send forms");
  }
}
class Blob {
  constructor() {
    throw new Error("an agent can't send files");
  }
}

Object.assign(globalThis, { Headers, Request, Response, FormData, Blob });
