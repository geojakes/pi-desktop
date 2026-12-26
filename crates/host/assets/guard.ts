// Loaded by pi-host into every Pi it starts.
//
// pi-host runs one Pi per session. If an extension or a command replaced
// the session inside that Pi, the host's journal would no longer describe
// it. This extension cancels the replacement; new sessions and forks are
// made by the host instead.
//
// It also reports closed dialogs. Pi's RPC mode says nothing when a dialog
// times out or its extension gives up on it, so on Pi's `ui_prompt_end` this
// sends a status under a key that only pi-host reads. pi-host loads this
// extension first, so the report comes before anything another extension
// does next.
//
// And it says what a write changed. The result of Pi's `edit` tool carries a
// patch, but that of `write` does not, and once the file is written nobody can
// tell. So this reads the file before, and adds to the result's `details`
// either `created: true` or, for a file that was there, a `patch` like that of
// `edit`. The model does not see `details`.
import { readFile, stat } from "node:fs/promises";
import { homedir } from "node:os";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { type ExtensionAPI, generateUnifiedPatch, isToolCallEventType } from "@earendil-works/pi-coding-agent";

// Pi waits while the patch is made, and the time grows with the square of the lines: 0.3 s for this many.
const MOST_LINES = 2000;
const MOST_BYTES = 256 * 1024;

const lines = (text: string) => text.split("\n").length;

/** The file that Pi's write tool means by `path`. */
function target(path: string, cwd: string): string {
  let name = path.replace(/[\u00A0\u2000-\u200A\u202F\u205F\u3000]/g, " ").replace(/^@/, "");
  if (name === "~" || name.startsWith("~/")) name = homedir() + name.slice(1);
  if (name.startsWith("file://")) name = fileURLToPath(name);
  return resolve(cwd, name);
}

/** The text that is there now, `undefined` for no file, `null` if it is no text or too long for a patch. */
async function before(file: string): Promise<string | null | undefined> {
  try {
    const there = await stat(file);
    // A pipe or a device can keep its reader waiting for ever.
    if (!there.isFile() || there.size > MOST_BYTES) return null;
    const text = new TextDecoder("utf-8", { fatal: true }).decode(await readFile(file));
    return text.includes("\0") ? null : text;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "ENOENT" ? undefined : null;
  }
}

export default function (pi: ExtensionAPI) {
  const explain = (ctx: { ui: { notify(message: string, level: "warning"): void } }, what: string) =>
    ctx.ui.notify(`${what} was blocked: this session is managed by Pi Desktop. Start or fork sessions from the app.`, "warning");

  // An extension can bring its own, which may write to another computer.
  const isPisOwn = (tool: string) => pi.getAllTools().find((t) => t.name === tool)?.sourceInfo.source === "builtin";

  pi.on("ui_prompt_end", (_event, ctx) => {
    ctx.ui.setStatus("pi-host:dialogs", "closed");
  });

  // By the id of the call: what it means to do, and the text that it writes over.
  type Change = { file: string; path: unknown; content?: unknown; old: string | null | undefined };
  const changes = new Map<string, Change>();
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "write" && event.toolName !== "edit") return;
    const { path, content } = event.input as { path?: unknown; content?: unknown };
    if (typeof path !== "string") return;
    try {
      const file = target(path, ctx.cwd);
      // Pi asks about all calls of a message before it runs them. After another change nobody knows the old text.
      const isFirst = ![...changes.values()].some((change) => change.file === file);
      const change: Change = { file, path, content, old: null };
      changes.set(event.toolCallId, change);
      if (isFirst && isToolCallEventType("write", event) && isPisOwn("write")) change.old = await before(file);
    } catch {
      // Not a path. An error here would block the tool, so Pi's own error comes.
    }
  });
  pi.on("tool_result", (event) => {
    const change = changes.get(event.toolCallId);
    if (event.toolName !== "write" || !change || event.isError || event.details !== undefined) return;
    const { path, content } = event.input;
    // Another extension can have changed the call after this one saw it.
    if (path !== change.path || content !== change.content) return;
    const { old } = change;
    if (old === undefined) return { details: { created: true } };
    if (old === null || typeof path !== "string" || typeof content !== "string") return;
    if (content.length > MOST_BYTES || lines(old) + lines(content) > MOST_LINES) return;
    return { details: { patch: generateUnifiedPatch(path, old, content) } };
  });
  // Also after a call that was not allowed.
  pi.on("tool_execution_end", (event) => {
    changes.delete(event.toolCallId);
  });
  pi.on("agent_settled", () => changes.clear());

  pi.on("session_before_switch", async (event, ctx) => {
    explain(ctx, event.reason === "new" ? "Starting a new session here" : "Switching to another session here");
    return { cancel: true };
  });
  pi.on("session_before_fork", async (_event, ctx) => {
    explain(ctx, "Forking the session here");
    return { cancel: true };
  });
}
