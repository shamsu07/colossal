// Node's `fs`, `os`, `path` and `tty` as they are on a machine without files and terminals. Packages look
// for their settings, find none, and go on.
import { process } from "./process.js";

function notFound(call) {
  return (path) => {
    const error = new Error(`ENOENT: no such file or directory, ${call} '${path}'`);
    throw Object.assign(error, { code: "ENOENT", errno: -2, syscall: call, path });
  };
}

export const fs = { existsSync: () => false, readFileSync: notFound("open") };

export const os = {
  homedir: () => "/",
  hostname: () => "agent",
  platform: () => process.platform,
  arch: () => "wasm32",
};

function normalize(path) {
  const parts = [];
  for (const part of path.split("/")) {
    if (part === ".." && parts.length && parts.at(-1) !== "..") parts.pop();
    else if (part === ".." && path.startsWith("/")) continue;
    else if (part && part !== ".") parts.push(part);
  }
  return (path.startsWith("/") ? "/" : "") + parts.join("/") || ".";
}

export const path = {
  sep: "/",
  dirname: (path) => normalize(`${path}/..`),
  join: (...parts) => normalize(parts.filter(Boolean).join("/")),
  resolve: (...parts) => normalize(parts.reduce((from, part) => (part.startsWith("/") ? part : `${from}/${part}`), "/")),
};

export const tty = { isatty: () => false };
