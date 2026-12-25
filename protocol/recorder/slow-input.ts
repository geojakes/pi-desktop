// Test extension for recordings: takes a second for each message that begins
// with "Slowly", as an extension that looks something up first would.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  pi.on("input", async (event) => {
    if (event.text.startsWith("Slowly")) await new Promise((r) => setTimeout(r, 1000));
    return { action: "continue" };
  });
}
