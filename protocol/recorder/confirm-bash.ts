// Test extension used only by the "dialog" recordings: asks before every
// bash command, the way the optional pi-gates extension will.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash") return undefined;
    const ok = await ctx.ui.confirm("Run this command?", String(event.input.command));
    if (!ok) {
      ctx.ui.notify("Command blocked", "warning");
      return { block: true, reason: "Blocked by user" };
    }
    return undefined;
  });
}
