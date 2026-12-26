// Parts of a tool's input that its server wants in headers too, so that whatever stands between can see them.
// The rules are those of MCP 2026-07-28, "Custom Headers from Tool Parameters".

/** As far as this looks into a JSON schema. */
export interface Schema {
  [key: string]: unknown;
  type?: unknown;
  properties?: Record<string, Schema>;
}

interface Mirrored {
  header: string;
  path: string[];
}

const MARK = "x-mcp-header";

function* marksIn(schema: Schema, path: string[] = []): Generator<Mirrored & { type: unknown }> {
  if (MARK in schema) yield { header: String(schema[MARK]), path, type: schema.type };
  for (const [name, part] of Object.entries(schema.properties ?? {})) yield* marksIn(part, [...path, name]);
}

/** Says why a client may not offer a tool with this schema, if so. */
export function faultIn(schema: Schema): string | undefined {
  const marks = [...marksIn(schema)];
  const all = JSON.stringify(schema).split(`"${MARK}":`).length - 1;
  if (marks.length !== all) return "it wants a header for a part that isn't always at the same place";
  if (new Set(marks.map(({ header }) => header.toLowerCase())).size !== all) return "it wants a header twice";
  const wrong = marks.find(
    ({ header, type }) =>
      !/^[\w!#$%&'*+.^`|~-]+$/.test(header) || !["integer", "string", "boolean"].includes(String(type)),
  );
  return wrong && `it wants the header "${wrong.header}", which can't be`;
}

/** The headers for a call of this tool. */
export function headersFor(name: string, schema: Schema, input: unknown): Record<string, string> {
  const headers: Record<string, string> = { "mcp-name": plain(name) };
  for (const { header, path } of marksIn(schema)) {
    let value = input;
    for (const step of path) value = (value as Record<string, unknown> | null | undefined)?.[step];
    if (value !== undefined && value !== null) headers[`mcp-param-${header.toLowerCase()}`] = plain(String(value));
  }
  return headers;
}

/** As it is if a header can hold it, and otherwise in base64. */
function plain(value: string): string {
  const isPlain = /^[\x21-\x7e]([\t\x20-\x7e]*[\x21-\x7e])?$/.test(value) && !/^=\?base64\?.*\?=$/.test(value);
  return isPlain ? value : `=?base64?${new TextEncoder().encode(value).toBase64()}?=`;
}
