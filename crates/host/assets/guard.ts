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
    if ((await stat(file)).size > MOST_BYTES) return null;
    const text = new TextDecoder("utf-8", { fatal: true }).decode(await readFile(file));
    return text.includes("\0") ? null : text;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "ENOENT" ? undefined : null;
  }
}

export default function (pi: ExtensionAPI) {
  const explain = (ctx: { ui: { notify(message: string, level: "warning"): void } }, what: string) =>
    ctx.ui.notify(`${what} was blocked: this session is managed by Pi Desktop. Start or fork sessions from the app.`, "warning");

  pi.on("ui_prompt_end", (_event, ctx) => {
    ctx.ui.setStatus("pi-host:dialogs", "closed");
  });

  const overwritten = new Map<string, string | null | undefined>();
  pi.on("tool_call", async (event, ctx) => {
    if (!isToolCallEventType("write", event) || typeof event.input.path !== "string") return;
    try {
      overwritten.set(event.toolCallId, await before(target(event.input.path, ctx.cwd)));
    } catch {
      // Not a path. An error here would block the tool, so Pi's own error comes.
    }
  });
  pi.on("tool_result", (event) => {
    if (event.toolName !== "write" || !overwritten.has(event.toolCallId)) return;
    const old = overwritten.get(event.toolCallId);
    overwritten.delete(event.toolCallId);
    // Another extension's own `write` may say something of its own.
    if (event.isError || event.details !== undefined) return;
    if (old === undefined) return { details: { created: true } };
    const { path, content } = event.input;
    if (old === null || typeof path !== "string" || typeof content !== "string") return;
    if (content.length > MOST_BYTES || lines(old) + lines(content) > MOST_LINES) return;
    return { details: { patch: generateUnifiedPatch(path, old, content) } };
  });
  pi.on("agent_settled", () => overwritten.clear());

  pi.on("session_before_switch", async (event, ctx) => {
    explain(ctx, event.reason === "new" ? "Starting a new session here" : "Switching to another session here");
    return { cancel: true };
  });
  pi.on("session_before_fork", async (_event, ctx) => {
    explain(ctx, "Forking the session here");
    return { cancel: true };
  });
}
