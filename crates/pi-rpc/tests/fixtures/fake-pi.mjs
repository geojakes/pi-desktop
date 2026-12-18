// A stand-in for `pi --mode rpc` used by the integration tests.
// It answers `prompt` with a short scripted run and `get_state` with a fixed
// state, writes one stderr line, and exits when stdin closes.
let buffer = "";
const out = (record) => process.stdout.write(JSON.stringify(record) + "\n");
process.stderr.write("fake pi ready\n");
process.stdin.on("data", (chunk) => {
  buffer += chunk.toString("utf8");
  let i;
  while ((i = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, i);
    buffer = buffer.slice(i + 1);
    const cmd = JSON.parse(line);
    if (cmd.type === "get_state") {
      out({ id: cmd.id, type: "response", command: "get_state", success: true, data: { isStreaming: false } });
    } else if (cmd.type === "prompt") {
      out({ id: cmd.id, type: "response", command: "prompt", success: true, data: { disposition: "started" } });
      out({ type: "agent_start" });
      out({ type: "message_start", message: { role: "user", content: cmd.message, timestamp: 1 } });
      out({ type: "message_start", message: { role: "assistant", content: [] } });
      // U+2028 is valid inside a JSON string and must not split the record.
      out({ type: "message_update", assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: "line sep " } });
      out({ type: "message_update", assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: "echo: " + cmd.message } });
      out({ type: "message_end", message: { role: "assistant", content: [{ type: "text", text: "line sep echo: " + cmd.message }] } });
      out({ type: "agent_settled", aborted: false });
    } else {
      out({ id: cmd.id, type: "response", command: cmd.type, success: false, error: "unsupported in fake" });
    }
  }
});
process.stdin.on("end", () => process.exit(0));
