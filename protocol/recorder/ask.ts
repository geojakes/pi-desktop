// Test extension for recordings of dialogs that end without an answer, or
// that do not belong to the turn. ASK_MODE picks what happens before a bash
// command:
//
//   timeout   one question that times out
//   withdraw  one question that the extension itself gives up on
//   overlap   two questions at once; only the first times out
//   wait      a question that waits for ever, even after an abort, and a
//             follow-up question if the answer is no
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  const mode = process.env.ASK_MODE;
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash" || !mode) return undefined;
    const ask = (title: string, opts?: { timeout?: number; signal?: AbortSignal }) =>
      ctx.ui.confirm(title, String(event.input.command), opts);
    let ok = false;
    if (mode === "timeout") ok = await ask("Run this command?", { timeout: 400 });
    if (mode === "withdraw") ok = await ask("Run this command?", { signal: AbortSignal.timeout(400) });
    if (mode === "wait") ok = (await ask("Run this command?")) || (await ask("Run it in a sandbox?"));
    if (mode === "overlap") {
      const both = await Promise.all([ask("Run this command?", { timeout: 400 }), ask("Really run it?")]);
      ok = both.every(Boolean);
    }
    return ok ? undefined : { block: true, reason: "Nobody allowed it" };
  });
  pi.registerCommand("ask", {
    description: "Asks a question",
    handler: async (_args, ctx) => {
      const ok = await ctx.ui.confirm("Tidy up later?", "This question belongs to /ask, not to a turn.");
      ctx.ui.notify(ok ? "Will do" : "Left as it is", "info");
    },
  });
}
