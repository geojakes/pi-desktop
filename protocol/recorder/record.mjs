#!/usr/bin/env node
// Records real `pi --mode rpc` sessions into protocol/recordings/*.jsonl.
//
// Pi runs for real, with its real tools, in a throwaway project folder. Only
// the model is fake: a local OpenAI-compatible server (mock-model.mjs) that
// replies from a fixed script. No model key and no network are needed.
//
//   npm install            # once, installs the pinned Pi version
//   node record.mjs        # all scenarios
//   node record.mjs chat   # one scenario
//
// Set PI_BIN to record with another Pi build.
//
// Recording format (one JSON object per line):
//   {"recording":1,"scenario":"chat","pi":"1.10.0","description":"..."}
//   {"t":12,"in":{...}}       a command the client wrote to Pi's stdin
//   {"t":30,"out":{...}}      a record Pi wrote to stdout
//   {"t":31,"stderr":"..."}   a line Pi wrote to stderr
//   {"t":900,"exit":0}        Pi exited (code, or null after a signal)
// `t` is milliseconds since Pi started. Temporary paths are replaced with
// /work/project and /work/agent so recordings are stable.

import { spawn, execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startMockModel } from "./mock-model.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const outDir = path.resolve(here, "..", "recordings");
const piBin = process.env.PI_BIN ?? path.join(here, "node_modules", ".bin", "pi");

const isDialog = (r) => r.type === "extension_ui_request" && ["select", "confirm", "input", "editor"].includes(r.method);

// A PNG of 8 by 8 red pixels.
const RED_DOT =
  "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC";

// Each scenario: model replies, extra Pi args, and steps run in order. An
// `answer` step answers the next dialog, or the first one after record `from`.
const scenarios = {
  chat: {
    description: "One prompt, one streamed text reply, then get_state.",
    model: [{ text: "Hello! I'm Pi, running against a mock model. How can I help?", chunk: 6 }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Say hello" } },
      { waitFor: (r) => r.type === "agent_settled" },
      { send: { id: "r-2", type: "get_state" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
    ],
  },
  "tool-call": {
    description: "\"List the files here\": a bash tool call, its output, then a text reply.",
    model: [
      { text: "I'll list the files.", toolCall: { id: "call_ls_1", name: "bash", args: { command: "ls" } } },
      { text: "This folder holds README.md and a src folder with main.rs.", chunk: 7 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "list the files here" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  edits: {
    description: "Pi changes files: an edit in two places, a new file, a file written over, and an edit that fails.",
    guard: true,
    model: [
      {
        toolCall: {
          id: "call_edit_1",
          name: "edit",
          args: { path: "src/main.rs", edits: [{ oldText: "fn main() {", newText: "/// Says hello.\nfn main() {" }, { oldText: '"hello"', newText: '"hello, world"' }] },
        },
      },
      { toolCall: { id: "call_write_1", name: "write", args: { path: "docs/hello.md", content: "# Hello\n\nIt says hello.\n" } } },
      { toolCall: { id: "call_write_2", name: "write", args: { path: "README.md", content: "# Hello\n\nSee docs.\n" } } },
      { toolCall: { id: "call_edit_2", name: "edit", args: { path: "README.md", edits: [{ oldText: "not there", newText: "x" }] } } },
      { text: "Done.", chunk: 5 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Document the program" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  error: {
    description: "The model API keeps failing (HTTP 400); Pi retries once, then reports the final error.",
    settings: { retry: { baseDelayMs: 100, maxRetries: 1 } },
    model: [
      { status: 400, error: "Invalid request: the mock model refuses this prompt" },
      { status: 400, error: "Invalid request: the mock model refuses this prompt" },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Trigger an error" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  abort: {
    description: "A reply starts streaming, the client sends abort, Pi settles with aborted=true.",
    model: [{ text: "This is a long answer that will never finish because the client stops it.", chunk: 5, hangAfterChunks: 3 }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Write a long essay" } },
      { waitFor: (r) => r.type === "message_update" && r.assistantMessageEvent?.type === "text_delta", count: 2 },
      { send: { id: "r-2", type: "abort" } },
      { waitFor: (r) => r.type === "agent_settled" },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
    ],
  },
  retry: {
    description: "The model API is overloaded once (HTTP 503); Pi retries and succeeds.",
    settings: { retry: { baseDelayMs: 200 } },
    model: [{ status: 503, error: "overloaded" }, { text: "Answer after a retry.", chunk: 6 }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Try again if it fails" } },
      { waitFor: (r) => r.type === "agent_settled", timeoutMs: 60000 },
    ],
  },
  compaction: {
    description: "Two exchanges, then a manual compact command that summarizes the first.",
    settings: { compaction: { keepRecentTokens: 10 } },
    model: [
      { text: "Ownership is Rust's way of managing memory without a garbage collector.", chunk: 9 },
      { text: "Rust's ownership model frees memory when the owner goes out of scope.", chunk: 9 },
      { text: "## Goal\nExplain Rust ownership.\n\n## Progress\nExplained that memory is freed when the owner goes out of scope.", chunk: 20 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "What is ownership in Rust?" } },
      { waitFor: (r) => r.type === "agent_settled" },
      { send: { id: "r-2", type: "prompt", message: "Explain it in one sentence" } },
      { waitFor: (r) => r.type === "agent_settled" },
      { send: { id: "r-3", type: "compact" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-3", timeoutMs: 30000 },
    ],
  },
  dialog: {
    description: "An extension asks to confirm a bash command; the client allows it.",
    extension: "confirm-bash.ts",
    model: [
      { text: "Checking the folder.", toolCall: { id: "call_pwd_1", name: "bash", args: { command: "pwd" } } },
      { text: "You are in the project folder.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Where am I?" } },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, confirmed: true }) },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-cancel": {
    description: "An extension asks to confirm a bash command; the client cancels and the tool is blocked.",
    extension: "confirm-bash.ts",
    model: [
      { text: "Deleting the build folder.", toolCall: { id: "call_rm_1", name: "bash", args: { command: "rm -rf build" } } },
      { text: "Understood, I won't delete it.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Clean the build" } },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, cancelled: true }) },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-deny": {
    description: "An extension asks to confirm a bash command; the client answers no and the tool is blocked.",
    extension: "confirm-bash.ts",
    model: [
      { text: "Removing the temp files.", toolCall: { id: "call_rm_2", name: "bash", args: { command: "rm -f *.tmp" } } },
      { text: "Okay, I left the files alone.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Remove the temp files" } },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, confirmed: false }) },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-select": {
    description: "An extension asks how to handle a bash command with a select dialog; the client picks \"Run it\".",
    extension: "select-bash.ts",
    model: [
      { text: "Counting the files.", toolCall: { id: "call_ls_2", name: "bash", args: { command: "ls | wc -l" } } },
      { text: "There are 2 entries in this folder.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "How many files are here?" } },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, value: "Run it" }) },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-timeout": {
    description: "An extension asks with a timeout; nobody answers, so Pi closes the dialog itself and the tool is blocked.",
    extension: "ask.ts",
    env: { ASK_MODE: "timeout" },
    model: [
      { text: "Checking the folder.", toolCall: { id: "call_pwd_2", name: "bash", args: { command: "pwd" } } },
      { text: "Nobody allowed the command.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Where am I?" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-withdraw": {
    description: "An extension asks, then gives up on its question; Pi closes the dialog itself.",
    extension: "ask.ts",
    env: { ASK_MODE: "withdraw" },
    model: [
      { text: "Checking the folder.", toolCall: { id: "call_pwd_3", name: "bash", args: { command: "pwd" } } },
      { text: "The question was withdrawn.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Where am I?" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-overlap": {
    description: "Two questions at once: the first times out while the second waits; then the client answers the second.",
    extension: "ask.ts",
    env: { ASK_MODE: "overlap" },
    model: [
      { text: "Checking the folder.", toolCall: { id: "call_pwd_4", name: "bash", args: { command: "pwd" } } },
      { text: "One of the two questions got no answer.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Where am I?" } },
      { waitFor: isDialog },
      { sleep: 800 },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, confirmed: true }) },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "dialog-abort": {
    description: "The client aborts while a dialog is open that its extension did not tie to the abort. Cancelling it opens another; the turn ends once that is cancelled too.",
    extension: "ask.ts",
    env: { ASK_MODE: "wait" },
    model: [{ text: "Checking the folder.", toolCall: { id: "call_pwd_5", name: "bash", args: { command: "pwd" } } }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Where am I?" } },
      { waitFor: isDialog },
      { send: { id: "r-2", type: "abort" } },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, cancelled: true }), from: 0 },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, cancelled: true }) },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
    ],
  },
  "dialog-command": {
    description: "A slash command asks a question while a turn runs; the turn settles first, then the client answers.",
    extension: "ask.ts",
    model: [
      { text: "Let me look.", toolCall: { id: "call_sleep_2", name: "bash", args: { command: "sleep 1; ls" } } },
      { text: "There is a README.md and a src folder.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "What is in this folder?" } },
      { waitFor: (r) => r.type === "tool_execution_start" },
      { send: { id: "r-2", type: "prompt", message: "/ask" } },
      { waitFor: (r) => r.type === "agent_settled" },
      { answer: (req) => ({ type: "extension_ui_response", id: req.id, confirmed: true }), from: 0 },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
    ],
  },
  "user-bash": {
    description: "One prompt, then a bash command from the client that takes a second.",
    model: [{ text: "Hello!", chunk: 6 }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Say hello" } },
      { waitFor: (r) => r.type === "agent_settled" },
      { send: { id: "r-2", type: "bash", command: "sleep 1; echo finished" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
    ],
  },
  "steer": {
    description: "A second prompt sent with streamingBehavior=steer while a tool runs.",
    model: [
      { text: "Let me look.", toolCall: { id: "call_sleep_1", name: "bash", args: { command: "sleep 1; ls" } } },
      { text: "Noted: you asked me to also mention the README. It is in the project root.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "What is in this folder?" } },
      { waitFor: (r) => r.type === "tool_execution_start" },
      { send: { id: "r-2", type: "prompt", message: "Also mention the README", streamingBehavior: "steer" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "queue-remove": {
    description: "While a tool runs, a message to steer and one for later are queued. The client takes the first out: it clears the queue and sends the second again.",
    model: [
      { text: "Let me look.", toolCall: { id: "call_sleep_3", name: "bash", args: { command: "sleep 3; ls" } } },
      { text: "There is a README.md and a src folder.", chunk: 8 },
      { text: "It has one line.", chunk: 8 },
    ],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "What is in this folder?" } },
      { waitFor: (r) => r.type === "tool_execution_start" },
      { send: { id: "r-2", type: "prompt", message: "Skip the src folder", streamingBehavior: "steer" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
      { send: { id: "r-3", type: "prompt", message: "Then read the README", streamingBehavior: "followUp" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-3" },
      { send: { id: "r-4", type: "clear_queue" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-4" },
      { send: { id: "r-5", type: "prompt", message: "Then read the README", streamingBehavior: "followUp" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  "queue-stop": {
    description: "While a tool runs, two messages are queued. The client stops Pi as its terminal does on Esc: it clears the queue, then aborts.",
    model: [{ text: "Let me look.", toolCall: { id: "call_sleep_4", name: "bash", args: { command: "sleep 20; ls" } } }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "What is in this folder?" } },
      { waitFor: (r) => r.type === "tool_execution_start" },
      { send: { id: "r-2", type: "prompt", message: "Skip the src folder", streamingBehavior: "steer" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
      { send: { id: "r-3", type: "prompt", message: "Then read the README", streamingBehavior: "followUp" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-3" },
      { send: { id: "r-4", type: "clear_queue" } },
      { send: { id: "r-5", type: "abort" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-5" },
    ],
  },
  "queue-together": {
    description: "While a tool runs, two messages are written together. Pi queues both before it answers either. Then the client stops Pi.",
    model: [{ text: "Let me look.", toolCall: { id: "call_sleep_5", name: "bash", args: { command: "sleep 20; ls" } } }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "What is in this folder?" } },
      { waitFor: (r) => r.type === "tool_execution_start" },
      { send: { id: "r-2", type: "prompt", message: "Skip the src folder", streamingBehavior: "steer" } },
      { send: { id: "r-3", type: "prompt", message: "Then read the README", streamingBehavior: "steer" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-3" },
      { send: { id: "r-4", type: "clear_queue" } },
      { send: { id: "r-5", type: "abort" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-5" },
    ],
  },
  "stop-early": {
    description: "The client stops Pi while an input hook still works on the prompt, so Pi begins after the abort. The client stops it again, and then sends another prompt.",
    extension: "slow-input.ts",
    model: [{ text: "Hello again.", chunk: 5 }],
    steps: [
      { send: { id: "r-1", type: "prompt", message: "Slowly look at this folder" } },
      { sleep: 500 },
      { send: { id: "r-2", type: "clear_queue" } },
      { send: { id: "r-3", type: "abort" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-1" },
      { send: { id: "r-4", type: "clear_queue" } },
      { send: { id: "r-5", type: "abort" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-5" },
      { send: { id: "r-6", type: "prompt", message: "Say hello" } },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
  controls: {
    description: "The client asks for the state, models, thinking levels and commands, takes another model and level, and sends a picture.",
    extension: "ask.ts",
    models: [
      { id: "mock-1", name: "Mock model", contextWindow: 32000, maxTokens: 4096 },
      { id: "mock-2", name: "Mock model that sees", contextWindow: 32000, maxTokens: 4096, reasoning: true, input: ["text", "image"] },
    ],
    model: [{ text: "A red dot.", chunk: 5 }],
    steps: [
      { send: { id: "r-1", type: "get_state" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-1" },
      { send: { id: "r-2", type: "get_available_models" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-2" },
      { send: { id: "r-3", type: "get_available_thinking_levels" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-3" },
      { send: { id: "r-4", type: "get_commands" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-4" },
      { send: { id: "r-5", type: "set_model", provider: "mock", modelId: "mock-2" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-5" },
      { send: { id: "r-6", type: "set_thinking_level", level: "high" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-6" },
      { send: { id: "r-7", type: "get_available_thinking_levels" } },
      { waitFor: (r) => r.type === "response" && r.id === "r-7" },
      {
        send: {
          id: "r-8",
          type: "prompt",
          message: "What is this?",
          streamingBehavior: "steer",
          images: [{ type: "image", mimeType: "image/png", data: RED_DOT }],
        },
      },
      { waitFor: (r) => r.type === "agent_settled" },
    ],
  },
};

function piVersion() {
  return execFileSync(piBin, ["--version"], { encoding: "utf8", env: { ...process.env, PI_OFFLINE: "1" } }).trim();
}

function makeProject() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pi-rec-"));
  const project = path.join(root, "project");
  const agent = path.join(root, "agent");
  fs.mkdirSync(path.join(project, "src"), { recursive: true });
  fs.mkdirSync(agent, { recursive: true });
  fs.writeFileSync(path.join(project, "README.md"), "# Sample project\n");
  fs.writeFileSync(path.join(project, "src", "main.rs"), 'fn main() {\n    println!("hello");\n}\n');
  return { root, project: fs.realpathSync(project), agent: fs.realpathSync(agent) };
}

async function record(name, scenario, version) {
  const mock = await startMockModel(scenario.model);
  const dirs = makeProject();
  fs.writeFileSync(
    path.join(dirs.agent, "models.json"),
    JSON.stringify(
      {
        providers: {
          mock: {
            baseUrl: mock.baseUrl,
            api: "openai-completions",
            apiKey: "mock-key",
            models: scenario.models ?? [{ id: "mock-1", name: "Mock model", contextWindow: 32000, maxTokens: 4096 }],
          },
        },
      },
      null,
      2,
    ),
  );
  fs.writeFileSync(path.join(dirs.agent, "settings.json"), JSON.stringify(scenario.settings ?? {}, null, 2));

  const args = ["--mode", "rpc", "--no-session", "--provider", "mock", "--model", "mock-1", "--no-skills", "--no-context-files", "--approve"];
  // pi-host's guard, first as pi-host loads it: it reports dialogs that Pi closed, and what a write changed.
  if (scenario.guard || scenario.extension === "ask.ts") args.push("-e", path.resolve(here, "../../crates/host/assets/guard.ts"));
  if (scenario.extension) args.push("-e", path.join(here, scenario.extension));

  const started = Date.now();
  const lines = [];
  const scrub = (s) =>
    s
      .split(dirs.project).join("/work/project")
      .split(dirs.agent).join("/work/agent")
      .split(dirs.root).join("/work")
      .split(here).join("/work/recorder")
      .split(mock.baseUrl).join("http://127.0.0.1:9/v1");
  const log = (entry) => lines.push(scrub(JSON.stringify({ t: Date.now() - started, ...entry })));

  const child = spawn(piBin, args, {
    cwd: dirs.project,
    env: { ...process.env, PI_CODING_AGENT_DIR: dirs.agent, PI_OFFLINE: "1", NO_COLOR: "1", ...scenario.env },
    stdio: ["pipe", "pipe", "pipe"],
  });

  const records = [];
  const waiters = [];
  const notify = () => waiters.slice().forEach((w) => w());
  let buf = Buffer.alloc(0);
  child.stdout.on("data", (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    let i;
    while ((i = buf.indexOf(0x0a)) >= 0) {
      let line = buf.subarray(0, i).toString("utf8");
      buf = buf.subarray(i + 1);
      if (line.endsWith("\r")) line = line.slice(0, -1);
      if (!line) continue;
      const rec = JSON.parse(line);
      records.push(rec);
      log({ out: rec });
      notify();
    }
  });
  let errBuf = "";
  child.stderr.on("data", (c) => {
    errBuf += c.toString("utf8");
    let i;
    while ((i = errBuf.indexOf("\n")) >= 0) {
      const line = errBuf.slice(0, i);
      errBuf = errBuf.slice(i + 1);
      if (line.trim()) log({ stderr: line });
    }
  });
  const exited = new Promise((resolve) => child.on("exit", (code, signal) => resolve({ code, signal })));

  const send = (cmd) => {
    log({ in: cmd });
    child.stdin.write(JSON.stringify(cmd) + "\n");
  };

  // Waits until `count` records after position `from` match `pred`.
  const waitFor = (pred, from, count = 1, timeoutMs = 20000) =>
    new Promise((resolve, reject) => {
      const check = () => {
        let seen = 0;
        for (let k = from; k < records.length; k++) {
          if (pred(records[k])) {
            seen++;
            if (seen >= count) {
              cleanup();
              resolve(k + 1);
              return;
            }
          }
        }
      };
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error(`${name}: timed out waiting (have ${records.length} records)`));
      }, timeoutMs);
      const cleanup = () => {
        clearTimeout(timer);
        const idx = waiters.indexOf(check);
        if (idx >= 0) waiters.splice(idx, 1);
      };
      waiters.push(check);
      check();
    });

  let cursor = 0;
  try {
    for (const step of scenario.steps) {
      if (step.send) send(step.send);
      else if (step.waitFor) cursor = await waitFor(step.waitFor, cursor, step.count, step.timeoutMs);
      else if (step.sleep) await new Promise((r) => setTimeout(r, step.sleep));
      else if (step.answer) {
        cursor = await waitFor(isDialog, step.from ?? cursor);
        await new Promise((r) => setTimeout(r, 150)); // a person takes a moment to answer
        send(step.answer(records[cursor - 1]));
      }
    }
    // Let trailing records arrive, then shut down the documented way.
    await new Promise((r) => setTimeout(r, 200));
    child.stdin.end();
    const { code } = await Promise.race([
      exited,
      new Promise((r) => setTimeout(() => (child.kill("SIGKILL"), r({ code: null })), 10000)),
    ]);
    log({ exit: code });
  } catch (err) {
    console.error(lines.join("\n"));
    throw err;
  } finally {
    child.kill("SIGKILL");
    await mock.close();
    fs.rmSync(dirs.root, { recursive: true, force: true });
  }

  const header = JSON.stringify({ recording: 1, scenario: name, pi: version, description: scenario.description });
  fs.mkdirSync(outDir, { recursive: true });
  const file = path.join(outDir, `${name}.jsonl`);
  fs.writeFileSync(file, [header, ...lines].join("\n") + "\n");
  console.log(`recorded ${name}: ${lines.length} lines -> ${path.relative(process.cwd(), file)}`);
}

const version = piVersion();
const wanted = process.argv.slice(2);
for (const [name, scenario] of Object.entries(scenarios)) {
  if (wanted.length && !wanted.includes(name)) continue;
  await record(name, scenario, version);
}
