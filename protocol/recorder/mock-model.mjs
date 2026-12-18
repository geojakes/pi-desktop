// A tiny OpenAI-compatible Chat Completions server for recording real Pi
// sessions without a model key. Each request takes the next reply from a
// script. A reply is one of:
//
//   { text: "Hello", chunk: 6, delayMs: 20 }        streamed text
//   { toolCall: { name: "bash", args: {...} } }     one streamed tool call
//   { status: 500, error: "boom" }                  an HTTP error
//   { text: "...", hangAfterChunks: 3 }             stream a little, then stall
//                                                   (used for abort recordings)
//
// The server never calls a real model. It is used only by record.mjs.

import http from "node:http";

export function startMockModel(script) {
  let index = 0;
  const requests = [];
  const server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      if (req.method === "GET" && req.url.endsWith("/models")) {
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify({ object: "list", data: [{ id: "mock-1", object: "model" }] }));
        return;
      }
      let parsed = {};
      try {
        parsed = JSON.parse(body || "{}");
      } catch {}
      requests.push(parsed);
      const reply = script[index++] ?? { text: "(the mock model has no more replies)" };
      serve(reply, parsed, req, res).catch(() => res.destroy());
    });
  });
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      resolve({
        baseUrl: `http://127.0.0.1:${port}/v1`,
        requests,
        close: () =>
          new Promise((r) => {
            server.closeAllConnections?.();
            server.close(() => r());
          }),
      });
    });
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function serve(reply, request, req, res) {
  if (reply.status) {
    res.writeHead(reply.status, { "content-type": "application/json" });
    res.end(JSON.stringify({ error: { message: reply.error ?? "error", type: "server_error" } }));
    return;
  }
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache", connection: "keep-alive" });
  const id = `chatcmpl-mock-${Math.random().toString(36).slice(2, 10)}`;
  const base = { id, object: "chat.completion.chunk", created: 1765000000, model: request.model ?? "mock-1" };
  const send = (obj) => res.write(`data: ${JSON.stringify({ ...base, ...obj })}\n\n`);
  const delay = reply.delayMs ?? 15;
  let closed = false;
  res.on("close", () => (closed = true));

  send({ choices: [{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }] });

  if (reply.text !== undefined) {
    const size = reply.chunk ?? 8;
    const chunks = [];
    for (let i = 0; i < reply.text.length; i += size) chunks.push(reply.text.slice(i, i + size));
    let n = 0;
    for (const c of chunks) {
      if (closed) return;
      await sleep(delay);
      send({ choices: [{ index: 0, delta: { content: c }, finish_reason: null }] });
      n++;
      if (reply.hangAfterChunks && n >= reply.hangAfterChunks) {
        // Stall until the client gives up (Pi aborts the request).
        while (!closed) await sleep(50);
        return;
      }
    }
  }

  let finish = "stop";
  if (reply.toolCall) {
    finish = "tool_calls";
    const callId = reply.toolCall.id ?? `call_${Math.random().toString(36).slice(2, 10)}`;
    const args = JSON.stringify(reply.toolCall.args ?? {});
    await sleep(delay);
    send({
      choices: [
        {
          index: 0,
          delta: { tool_calls: [{ index: 0, id: callId, type: "function", function: { name: reply.toolCall.name, arguments: "" } }] },
          finish_reason: null,
        },
      ],
    });
    for (let i = 0; i < args.length; i += 12) {
      await sleep(delay);
      send({ choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: args.slice(i, i + 12) } }] }, finish_reason: null }] });
    }
  }

  await sleep(delay);
  const promptTokens = 120 + JSON.stringify(request.messages ?? []).length / 4;
  send({
    choices: [{ index: 0, delta: {}, finish_reason: finish }],
    usage: { prompt_tokens: Math.round(promptTokens), completion_tokens: 20, total_tokens: Math.round(promptTokens) + 20 },
  });
  res.write("data: [DONE]\n\n");
  res.end();
}
