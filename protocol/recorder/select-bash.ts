// Test extension used only by the "dialog-select" recording: asks how to
// handle every bash command with a select dialog.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash") return undefined;
    const choice = await ctx.ui.select(`Run \`${String(event.input.command)}\`?`, ["Run it", "Skip it"]);
    if (choice !== "Run it") {
      ctx.ui.notify(`Skipped (choice: ${choice ?? "none"})`, "warning");
      return { block: true, reason: "Skipped by user" };
    }
    return undefined;
  });
}
