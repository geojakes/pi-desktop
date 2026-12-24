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
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  const explain = (ctx: { ui: { notify(message: string, level: "warning"): void } }, what: string) =>
    ctx.ui.notify(`${what} was blocked: this session is managed by Pi Desktop. Start or fork sessions from the app.`, "warning");

  pi.on("ui_prompt_end", (_event, ctx) => {
    ctx.ui.setStatus("pi-host:dialogs", "closed");
  });
  pi.on("session_before_switch", async (event, ctx) => {
    explain(ctx, event.reason === "new" ? "Starting a new session here" : "Switching to another session here");
    return { cancel: true };
  });
  pi.on("session_before_fork", async (_event, ctx) => {
    explain(ctx, "Forking the session here");
    return { cancel: true };
  });
}
