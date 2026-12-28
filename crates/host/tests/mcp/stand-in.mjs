// Stands in for other people's servers in the tests of `../mcp.rs`.
//
//   node stand-in.mjs stdio <file> [words…]   an MCP server that Pi starts. It
//                                             notes its process id in the file.
//   node stand-in.mjs http                    prints its port. Has an MCP server
//                                             at /mcp that needs a sign-in, the
//                                             pages for that, and at /v1 a model
//                                             that calls the tool "greet" of the
//                                             server it is asked about.
import { appendFileSync } from "node:fs";
import http from "node:http";
import { createInterface } from "node:readline";

const [mode, file, ...words] = process.argv.slice(2);

/** The answer to an MCP message, or nothing if it needs none. */
function mcp({ id, method, params }, greeting) {
  const results = {
    initialize: () => ({
      protocolVersion: params.protocolVersion,
      capabilities: { tools: {} },
      serverInfo: { name: "stand-in", version: "1" },
    }),
    ping: () => ({}),
    "tools/list": () => ({
      tools: [{ name: "greet", description: "Says hello", inputSchema: { type: "object", properties: {} } }],
    }),
    "tools/call": () => ({ content: [{ type: "text", text: greeting }] }),
  };
  if (id === undefined) return undefined;
  const result = results[method]?.();
  return { jsonrpc: "2.0", id, ...(result ? { result } : { error: { code: -32601, message: "Not here." } }) };
}

if (mode === "stdio") {
  appendFileSync(file, `${process.pid}:${Date.now()}\n`);
  createInterface({ input: process.stdin })
    .on("line", (line) => {
      const answer = mcp(JSON.parse(line), `Hello from ${words.join("|")}${process.env.NOTES_KEY ? " with the key" : ""}`);
      if (answer) console.log(JSON.stringify(answer));
    })
    .on("close", () => process.exit());
} else {
  // Each sign-in ends the one before it, as with many real servers.
  let count = 0;
  let renewals = 0;
  let [access, refresh] = ["none", "none"];
  const server = http.createServer(async (req, res) => {
    const origin = `http://127.0.0.1:${server.address().port}`;
    const url = new URL(req.url, origin);
    let body = "";
    for await (const part of req) body += part;
    const say = (status, value, headers = {}) => {
      res.writeHead(status, { "content-type": "application/json", ...headers });
      res.end(value === undefined ? undefined : JSON.stringify(value));
    };
    switch (url.pathname) {
      case "/mcp": {
        if (req.headers.authorization !== `Bearer ${access}`) {
          const where = `${origin}/.well-known/oauth-protected-resource/mcp`;
          return say(401, {}, { "www-authenticate": `Bearer resource_metadata="${where}"` });
        }
        if (req.method !== "POST") return say(405, {});
        const answer = mcp(JSON.parse(body), "Hello from the web");
        return answer ? say(200, answer) : say(202);
      }
      case "/keyed": {
        const { authorization, "x-team": team } = req.headers;
        if (authorization !== "Bearer secret-$token" || team !== "secret-team") return say(403, { error: "Who is it?" });
        if (req.method !== "POST") return say(405, {});
        const answer = mcp(JSON.parse(body), "Hello with a key");
        return answer ? say(200, answer) : say(202);
      }
      case "/.well-known/oauth-protected-resource/mcp":
        return say(200, { resource: `${origin}/mcp`, authorization_servers: [origin] });
      case "/.well-known/oauth-authorization-server":
        return say(200, {
          issuer: origin,
          authorization_endpoint: `${origin}/authorize`,
          token_endpoint: `${origin}/token`,
          registration_endpoint: `${origin}/register`,
          response_types_supported: ["code"],
          grant_types_supported: ["authorization_code", "refresh_token"],
          code_challenge_methods_supported: ["S256"],
          token_endpoint_auth_methods_supported: ["none"],
        });
      case "/register":
        return say(201, { ...JSON.parse(body), client_id: "client" });
      case "/token": {
        const asked = new URLSearchParams(body);
        const again = asked.get("grant_type") === "refresh_token";
        if (again ? asked.get("refresh_token") !== refresh : asked.get("code") !== "good") {
          return say(400, { error: "invalid_grant" });
        }
        count += 1;
        [access, refresh] = [`secret-access-${count}`, `secret-refresh-${count}`];
        const tokens = { access_token: access, refresh_token: refresh, token_type: "Bearer", expires_in: 3600 };
        if (again) {
          renewals += 1;
          await new Promise((done) => setTimeout(done, 1000));
        }
        return say(200, tokens);
      }
      case "/expire":
        access = "none";
        return say(200);
      case "/renewals":
        return say(200, renewals);
      case "/v1/chat/completions":
        return model(JSON.parse(body), res);
      default:
        return say(404, {});
    }
  });
  server.listen(0, "127.0.0.1", () => console.log(server.address().port));
}

/**
 * Calls the tool, or the one that the text names with its arguments, and then says what that gave. Or says all that it
 * was told, for `recite`.
 */
function model({ messages }, res) {
  const text = ({ content }) => (typeof content === "string" ? content : (content ?? []).map((c) => c.text ?? "").join(""));
  const last = messages.at(-1);
  const name = /greet with (\w+)/.exec(text(last))?.[1];
  const code = `return await tools.mcp__${name}__greet({})`;
  const [, tool, args] = /^use (\w+) (.*)$/s.exec(text(last)) ?? [];
  const all = /^use all (.*)$/s.exec(text(last))?.[1];
  const call = ([name, args], index) => ({ index, id: `m${index}`, type: "function", function: { name, arguments: JSON.stringify(args) } });
  const done = messages.filter((m) => m.role === "tool").length;
  const list = messages.map((m) => /^one by one (.*)$/s.exec(text(m))?.[1]).find(Boolean);
  const next = list && JSON.parse(list)[done];
  const said = messages.filter((m) => m.role === "user").map(text);
  const delta =
    next ? { tool_calls: [call(next, done)] } :
    all ? { tool_calls: JSON.parse(all).map(call) } :
    text(last) === "recite" ? { content: `You said: ${said.join(", ")}.` } :
    last.role === "tool"
      ? { content: `It said: ${text(last)}` }
      : tool
        ? { tool_calls: [{ index: 0, id: "t1", type: "function", function: { name: tool, arguments: args } }] }
        : name
          ? { tool_calls: [{ index: 0, id: "t1", type: "function", function: { name: "codemode", arguments: JSON.stringify({ code }) } }] }
          : { content: "Nothing to do." };
  res.writeHead(200, { "content-type": "text/event-stream" });
  const send = (choice) =>
    res.write(`data: ${JSON.stringify({ id: "c", object: "chat.completion.chunk", created: 1, model: "mock", choices: [{ index: 0, ...choice }] })}\n\n`);
  send({ delta: { role: "assistant", ...delta }, finish_reason: null });
  send({ delta: {}, finish_reason: delta.tool_calls ? "tool_calls" : "stop" });
  res.end("data: [DONE]\n\n");
}
