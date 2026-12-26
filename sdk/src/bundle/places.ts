// Places in the author's own files, for places in the script that was made of them.
import { SourceMap } from "node:module";

/** Puts the author's files and lines into a text that names lines of `agent.js`, such as an error's stack. */
export function inAuthorsFiles(text: string, map: string): string {
  const files = new SourceMap(JSON.parse(map));
  return text.replace(/\bagent\.js:(\d+):(\d+)/g, (place, line, column) => {
    const origin = files.findOrigin(Number(line), Number(column));
    return "fileName" in origin ? `${origin.fileName}:${origin.lineNumber}:${origin.columnNumber}` : place;
  });
}
