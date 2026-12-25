// Runs in a Pi of its own, which pi-host starts while somebody looks at the
// model providers in the app. That Pi has no session and no model to talk to.
//
// It lists the providers that the installed Pi knows, and saves and removes
// their API keys with Pi's own code, so that Pi in the terminal and in the
// app's sessions finds what it expects in `auth.json`.
//
// pi-host sends each message as the argument of the command below, and reads
// the answers from a status under the same name. Both are the messages of
// `GET /providers/live` in `protocol/schema`. They can contain an API key, so
// nothing here may be logged.
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { CredentialSynchronizationError, type ExtensionAPI, getAgentDir, ModelRuntime, readStoredCredential, SettingsManager } from "@earendil-works/pi-coding-agent";

const CHANNEL = "pi-host:providers";

/** Need more than one key, credentials of a cloud, or an account. */
const TAKE_NO_KEY = [
  "amazon-bedrock",
  "azure",
  "cloudflare-ai-gateway",
  "cloudflare-workers-ai",
  "github-copilot",
  "google-vertex",
];

const KEY_PAGES: Record<string, string> = {
  anthropic: "https://platform.claude.com/settings/keys",
  openai: "https://platform.openai.com/api-keys",
  google: "https://aistudio.google.com/apikey",
  openrouter: "https://openrouter.ai/settings/keys",
};

const CHECK_TIMEOUT_MS = 30_000;
const CATALOG_TIMEOUT_MS = 15_000;
/** The codes that the user types elsewhere are good for as long. */
const SIGN_IN_TIMEOUT_MS = 15 * 60_000;
/** How often to look whether Pi in the terminal has changed something. */
const WATCH_MS = 1_000;

const KEYCHAIN_SERVICE = "Pi Desktop";
/** A file here names a Keychain item that may have to be deleted. */
const DOUBTFUL_ITEMS = join(process.cwd(), "keychain-items");
/** When each saved sign-in was last seen to change. */
const CHANGES = join(process.cwd(), "changes.json");
/** Set by pi-host where there is a Keychain: the `security` tool of macOS. */
const securityTool = process.env.PI_HOST_SECURITY_TOOL || undefined;

type Runtime = Awaited<ReturnType<typeof ModelRuntime.create>>;
type Provider = NonNullable<ReturnType<Runtime["getProvider"]>>;
type Interaction = Parameters<Runtime["login"]>[2];
type Question = Parameters<Interaction["prompt"]>[0];
type Send = (message: object) => void;

class Refused extends Error {}

const text = (error: unknown) => (error instanceof Error ? error.message : String(error));

export default function (pi: ExtensionAPI) {
  let helper: Helper | undefined;
  pi.registerCommand(CHANNEL, {
    description: "Used by Pi Desktop",
    handler: async (args, ctx) => {
      helper ??= new Helper((message) => ctx.ui.setStatus(CHANNEL, JSON.stringify(message)));
      helper.take(JSON.parse(args));
    },
  });
  // The client has gone. What is being written must be finished.
  pi.on("session_shutdown", () => helper?.close());
}

class Helper {
  private runtime: Runtime | undefined;
  private work: { stop: AbortController; done: Promise<void> } | undefined;
  private asked: { id: string; answer: (value: string) => void } | undefined;
  private questions = 0;
  private sent = "";
  private seen = "";
  /** Saved by this helper, perhaps with the same key as before. */
  private readonly saved = new Set<string>();
  private listing: Promise<void> = Promise.resolve();
  private readonly timer: ReturnType<typeof setInterval>;
  private readonly closed = new AbortController();

  constructor(private readonly send: Send) {
    this.timer = setInterval(() => {
      if (!this.work && files() !== this.seen) this.list();
    }, WATCH_MS);
  }

  take(message: any) {
    if (message.watch) {
      this.list();
      // What could not be deleted the last time. Nobody waits for it, because
      // it can wait for the user to unlock the Keychain.
      void sweepKeychain(undefined, this.closed.signal);
    } else if (message.connect)
      this.start(message.connect.provider, (id, signal) =>
        message.connect.with === "account" ? this.signIn(id, signal) : this.connect(id, signal),
      );
    else if (message.disconnect) this.start(message.disconnect.provider, (id) => this.disconnect(id));
    else if (message.cancel) this.work?.stop.abort();
    else if (message.answer && message.answer.id === this.asked?.id) this.asked?.answer(message.answer.value);
  }

  async close() {
    clearInterval(this.timer);
    this.closed.abort();
    this.work?.stop.abort();
    await this.work?.done;
    await this.runtime?.settleCredentialWrites();
  }

  /** Tells the client about all providers, if that is news. */
  private list() {
    this.listing = this.listing.then(async () => {
      // Before anything is read, so that no change is missed.
      const seen = files();
      try {
        if (seen !== this.seen || !this.runtime) {
          // It may be renewing an account's token, which must be saved.
          await this.runtime?.settleCredentialWrites();
          this.runtime = await ModelRuntime.create();
        }
        const list = JSON.stringify(describe(this.runtime, this.saved));
        this.saved.clear();
        this.seen = seen;
        if (list === this.sent) return;
        this.sent = list;
        this.send({ providers: JSON.parse(list) });
      } catch (error) {
        this.send({ failed: { message: `Pi could not list its model providers: ${text(error)}` } });
      }
    });
    return this.listing;
  }

  private start(provider: string, act: (provider: string, signal: AbortSignal) => Promise<object>) {
    if (this.work) {
      this.send({ failed: { provider, message: "Something else is still being done." } });
      return;
    }
    const stop = new AbortController();
    const run = async () => {
      let result: object;
      try {
        await this.listing;
        this.runtime ??= await ModelRuntime.create();
        result = await act(provider, stop.signal);
      } catch (error) {
        result = stop.signal.aborted
          ? { cancelled: { provider } }
          : { failed: { provider, message: text(error), ...(error instanceof Refused && { refused: true }) } };
      }
      this.asked = undefined;
      // First the list, so that it is true when the client hears the result.
      await this.list();
      this.work = undefined;
      this.send(result);
    };
    this.work = { stop, done: run() };
  }

  private provider(id: string) {
    const provider = this.runtime?.getProvider(id);
    if (!provider) throw new Error(`Pi knows no provider "${id}".`);
    return provider;
  }

  private ask(question: Question, whole: AbortSignal) {
    // A sign-in withdraws a question once the browser has come back.
    const signal = question.signal ? AbortSignal.any([whole, question.signal]) : whole;
    return new Promise<string>((resolve, reject) => {
      signal.throwIfAborted();
      const id = `q${++this.questions}`;
      // An answer that comes later does nothing.
      signal.addEventListener("abort", () => reject(signal.reason), { once: true });
      const answer = (value: string) => {
        this.asked = undefined;
        resolve(value);
      };
      this.asked = { id, answer };
      const kind = { secret: "secret", text: "text", select: "choice", manual_code: "code" }[question.type];
      const ask = { id, message: question.message, kind };
      if (question.type === "select") {
        const options = question.options.map(({ id, label }) => ({ id, label }));
        this.send({ ask: { ...ask, options } });
      } else {
        this.send({ ask: { ...ask, ...(question.placeholder && { placeholder: question.placeholder }) } });
      }
    });
  }

  private async connect(id: string, signal: AbortSignal): Promise<object> {
    const provider = this.provider(id);
    const login = provider.auth.apiKey?.login;
    if (!login || TAKE_NO_KEY.includes(id)) throw new Error(`${provider.name} can't be connected with only a key.`);

    // Pi's own questions, but its answer is not saved yet.
    const answers: string[] = [];
    const credential = await login({
      signal,
      notify: () => {},
      prompt: async (question) => {
        if (question.type !== "secret") throw new Error(`${provider.name} asks for more than a key.`);
        const answer = (await this.ask(question, signal)).trim();
        if (!/^[\x21-\x7e]+$/.test(answer)) throw new Error("This is not a key: it is empty, or has spaces in it.");
        answers.push(answer);
        return answer;
      },
    });
    const key = credential.key;
    if (!key || !answers.includes(key)) throw new Error(`${provider.name} can't be connected with only a key.`);

    this.send({ progress: { message: `Checking the key with ${provider.name}…` } });
    const note = await check(this.runtime!, id, provider.name, key, signal);
    signal.throwIfAborted();

    // Whatever happens next, one of these two is not needed after it.
    doubt(keychainAccount(id));
    const account = securityTool && `${id}.${randomBytes(6).toString("hex")}`;
    doubt(account);
    const saved = account ? readCommand(account) : literal(key);
    try {
      if (account) await addToKeychain(account, provider.name, key);
      let next = 0;
      await this.runtime!.login(id, "api_key", {
        notify: () => {},
        prompt: async () => {
          const answer = answers[next++];
          return answer === key ? saved : answer;
        },
      });
    } catch (error) {
      // It may be saved all the same: Pi then failed to load its models.
      if (storedKey(id) !== saved) {
        await sweepKeychain(id);
        throw error;
      }
    }
    this.saved.add(id);
    const keyLeft = await sweepKeychain(id);
    await this.getModels(provider, signal);
    return { connected: { provider: id, ...note, ...(keyLeft && { keyLeft }) } };
  }

  /** For providers that tell which models the user may use. */
  private async getModels({ id, name }: Provider, signal: AbortSignal) {
    this.send({ progress: { message: `Getting the models of ${name}…` } });
    const patience = AbortSignal.any([signal, AbortSignal.timeout(CATALOG_TIMEOUT_MS)]);
    await this.runtime!.refresh({ providers: [id], allowNetwork: true, signal: patience }).catch(() => {});
  }

  private async signIn(id: string, signal: AbortSignal): Promise<object> {
    const provider = this.provider(id);
    if (!accountSignIn(provider)) throw new Error(`${provider.name} has no sign-in with an account here.`);
    const patience = AbortSignal.any([signal, AbortSignal.timeout(SIGN_IN_TIMEOUT_MS)]);
    let progress: { message: string; url?: string; code?: string } = { message: "" };
    const interaction: Interaction = {
      signal: patience,
      prompt: (question) => this.ask(question, patience),
      notify: (event) => {
        if (event.type === "progress") progress = { message: event.message };
        else if (event.type === "info") progress.message = `${progress.message}\n${event.message}`.trim();
        else if (event.type === "auth_url") {
          progress = { message: "Finish the sign-in in your browser.", url: webPage(event.url) };
        } else {
          const { userCode: code, verificationUri } = event;
          progress = { message: "Enter this code in your browser:", url: webPage(verificationUri), code };
        }
        this.send({ progress });
      },
    };
    doubt(keychainAccount(id));
    try {
      const settings = SettingsManager.create(process.cwd());
      await this.runtime!.login(id, "oauth", interaction, { getDeviceId: () => settings.getOrCreateDeviceId() });
    } catch (error) {
      // This one means that it is saved, and that only its models are missing.
      // What is stored does not tell: another Pi can have changed it meanwhile.
      if (!(error instanceof CredentialSynchronizationError)) {
        await sweepKeychain(id);
        if (patience.aborted && !signal.aborted) throw new Error("This took too long. Try again.");
        throw new Error(withoutTokens(text(error)));
      }
    }
    this.saved.add(id);
    const keyLeft = await sweepKeychain(id);
    await this.getModels(provider, signal);
    return { connected: { provider: id, ...(keyLeft && { keyLeft }) } };
  }

  private async disconnect(id: string): Promise<object> {
    doubt(keychainAccount(id));
    try {
      await this.runtime!.logout(id);
    } catch (error) {
      if (readStoredCredential(id)) throw error;
    }
    const keyLeft = await sweepKeychain(id);
    return { disconnected: { provider: id, ...(keyLeft && { keyLeft }) } };
  }
}

/** Changes when Pi's sign-ins or its own providers change. */
function files() {
  return ["auth.json", "models.json"]
    .map((name) => {
      const stat = statSync(join(getAgentDir(), name), { bigint: true, throwIfNoEntry: false });
      return stat ? `${stat.ino} ${stat.mtimeNs} ${stat.size}` : "";
    })
    .join("|");
}

/** What the button says, if the app can offer it. */
function accountSignIn({ id, name, auth }: Provider) {
  // Anthropic does not allow it in other apps than its own.
  if (!auth.oauth || id === "anthropic") return undefined;
  return auth.oauth.loginLabel ?? `Sign in with ${name}`;
}

/** The provider's server can name it, so it could be a file or a program. */
function webPage(url: string) {
  const { protocol, href } = new URL(url);
  if (protocol !== "https:" && protocol !== "http:") throw new Error("The provider sent an unknown kind of link.");
  return href;
}

/** An odd answer of the provider can be a part of the error. */
function withoutTokens(why: string) {
  const said = plain(why);
  return /_token|bearer/i.test(said) && said.includes("{") ? said.slice(0, said.indexOf("{")).trim() : said;
}

/**
 * Notes which sign-ins are others than the last time, and returns when that
 * happened. Pi keeps no such time. An app that has just started needs it to
 * know whether an error in a chat is about the sign-in of now.
 */
function changes(ids: readonly string[], saved: ReadonlySet<string>) {
  let old: Record<string, { is: string; at: number }> = {};
  try {
    old = JSON.parse(readFileSync(CHANGES, "utf8"));
  } catch {
    // Never written, or not to be read any more.
  }
  // Nothing in the file changed after this. Its other time can be set.
  const latest = statSync(join(getAgentDir(), "auth.json"), { throwIfNoEntry: false })?.ctimeMs ?? Date.now();
  const now: typeof old = {};
  for (const id of ids) {
    const stored = readStoredCredential(id);
    // Not the key itself.
    const is = stored ? createHash("sha256").update(JSON.stringify(stored)).digest("hex").slice(0, 16) : "";
    const before = old[id];
    if (saved.has(id)) now[id] = { is, at: Date.now() };
    else if (before?.is === is) now[id] = before;
    else if (before || is) now[id] = { is, at: Math.floor(latest) };
  }
  if (JSON.stringify(now) !== JSON.stringify(old)) {
    const next = `${CHANGES}.${process.pid}`;
    try {
      writeFileSync(next, JSON.stringify(now), { mode: 0o600 });
      renameSync(next, CHANGES);
    } catch {
      // The next one sees the same changes again.
    }
  }
  return now;
}

function describe(runtime: Runtime, saved: ReadonlySet<string>) {
  const changed = changes(
    runtime.getProviders().map((p) => p.id),
    saved,
  );
  return runtime.getProviders().map((provider) => {
    const { id, name } = provider;
    const status = runtime.getProviderAuthStatus(id);
    const stored = readStoredCredential(id);
    const from = stored
      ? stored.type === "oauth"
        ? "account"
        : "key"
      : status.source === "environment"
        ? "environment"
        : "settings";
    const takesKey = provider.auth.apiKey?.login !== undefined && !TAKE_NO_KEY.includes(id);
    const signIn = accountSignIn(provider);
    return {
      id,
      name,
      takesKey,
      ...(signIn && { accountSignIn: signIn }),
      state: status.configured ? "connected" : stored ? "unreadable" : "notConnected",
      ...((status.configured || stored) && { from }),
      ...(from === "environment" && status.label && { variable: status.label }),
      ...(KEY_PAGES[id] && { keyPage: KEY_PAGES[id] }),
      ...(changed[id] && { changedAt: changed[id].at }),
    };
  });
}

/**
 * Has a model of the provider say something short. Throws only if the
 * provider says that the key is wrong. Otherwise returns what the user should
 * know about the key.
 */
async function check(runtime: Runtime, id: string, name: string, key: string, signal: AbortSignal) {
  const price = (m: { cost: { input: number; output: number } }) => m.cost.input + m.cost.output;
  const models = [...runtime.getModels(id)].sort((a, b) => price(a) - price(b));
  // What is free, or has no price, may not need the key.
  const paid = models.filter((m) => price(m) > 0);
  let why = "Pi knows no model of it to try.";
  for (const model of (paid.length > 0 ? paid : models).slice(0, 3)) {
    let status: number | undefined;
    const patience = AbortSignal.any([signal, AbortSignal.timeout(CHECK_TIMEOUT_MS)]);
    const reply = await runtime.completeSimple(
      model,
      { messages: [{ role: "user", content: "Say hi.", timestamp: Date.now() }] },
      { apiKey: key, maxTokens: 16, maxRetries: 0, signal: patience, onResponse: (r) => void (status = r.status) },
    );
    signal.throwIfAborted();
    if (reply.stopReason !== "error" && reply.stopReason !== "aborted") return {};
    // Some providers repeat the key.
    why = (reply.errorMessage || `${name} did not answer.`).replaceAll(key, "…").slice(0, 500);
    if (patience.aborted) why = `${name} did not answer.`;
    status = /^\D{0,40}\b([45]\d\d)\b/.exec(why) ? Number(/\b([45]\d\d)\b/.exec(why)![1]) : status;
    if (status === 401 || /(invalid|incorrect|expired|unknown)[^.]{0,20}api.?key|api.?key[^.]{0,20}(invalid|not valid|incorrect|expired)/i.test(why)) {
      throw new Refused(`${name} did not accept this key: ${plain(why)}`);
    }
    // Google says "check your plan and billing details" when it is only too much at once.
    if (status === 429 && id === "google") break;
    if (status === 402 || /credit|billing|insufficient.{0,10}(quota|balance|funds)/i.test(why)) {
      return { noCredit: plain(why) };
    }
    // Perhaps only this model is not for this key.
    if (status !== 400 && status !== 403 && status !== 404) break;
  }
  return { notChecked: plain(why) };
}

/** What a provider means by `400 {"error": {"message": "…"}}`. */
function plain(why: string) {
  try {
    const { error } = JSON.parse(why.slice(why.indexOf("{")));
    return typeof error?.message === "string" ? error.message : why;
  } catch {
    return why;
  }
}

/** Pi reads `!` and `$` in a stored key as a command and a variable. */
const literal = (key: string) => key.replaceAll("$", "$$$$").replace(/^!/, "$!");

function storedKey(id: string) {
  const stored = readStoredCredential(id);
  return stored?.type === "api_key" ? stored.key : undefined;
}

// ----- the Keychain -----
//
// The key is read by the system's own tool, not by a part of Pi Desktop, so
// Pi in the terminal works without the app. The account is another one for
// each new key, because a running Pi reads a key only once per command.

const readCommand = (account: string) =>
  `!/usr/bin/security find-generic-password -s '${KEYCHAIN_SERVICE}' -a '${account}' -w`.replace("/usr/bin/security", securityTool!);

/** Where the key that is saved now is in the Keychain, if this put it there. */
function keychainAccount(id: string) {
  const account = / -a '([\w.-]+)' -w$/.exec(storedKey(id) ?? "")?.[1];
  return account && securityTool && storedKey(id) === readCommand(account) ? account : undefined;
}

async function addToKeychain(account: string, name: string, key: string) {
  const hex = Buffer.from(key).toString("hex");
  const label = `Pi Desktop: ${name.replace(/[^\w .-]/g, "")}`;
  // On stdin, because every program can see the arguments of others. As hex,
  // so that nothing in it is special to the tool.
  const command = `add-generic-password -s "${KEYCHAIN_SERVICE}" -a "${account}" -l "${label}" -X ${hex}\n`;
  if (command.length > 4000) throw new Error("This key is too long.");
  await new Promise<void>((resolve) => {
    const tool = spawn(securityTool!, ["-i"], { stdio: ["pipe", "ignore", "ignore"], timeout: 60_000 });
    tool.on("error", () => resolve());
    tool.on("close", () => resolve());
    tool.stdin.on("error", () => {});
    tool.stdin.end(command);
  });
  // The tool does not say whether that worked. This is what Pi will do.
  const read = await security(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", account, "-w"]);
  if (read.said.trim() !== key) {
    throw new Error("The key could not be saved in the Keychain. Is it locked?");
  }
}

/** Notes an item before anything is done that can leave it behind. */
function doubt(account: string | undefined) {
  if (!account) return;
  mkdirSync(DOUBTFUL_ITEMS, { recursive: true });
  writeFileSync(join(DOUBTFUL_ITEMS, account), String(process.pid));
}

/**
 * Deletes the noted items that `auth.json` does not use: those of this
 * provider, or all. Returns the one of this provider that is still there. It is
 * tried again the next time.
 */
async function sweepKeychain(id?: string, signal?: AbortSignal) {
  if (!securityTool) return undefined;
  let left: string | undefined;
  try {
    const items = readdirSync(DOUBTFUL_ITEMS);
    const path = join(getAgentDir(), "auth.json");
    // If this cannot be read, nothing is deleted.
    const inUse = statSync(path, { throwIfNoEntry: false }) ? JSON.stringify(JSON.parse(readFileSync(path, "utf8"))) : "";
    // Before anything is waited for: later, a note can be a new one.
    const unused = items.filter((account) => {
      if (id && providerOf(account) !== id) return false;
      const note = join(DOUBTFUL_ITEMS, account);
      const owner = Number(readFileSync(note, "utf8"));
      if (owner !== process.pid && isRunning(owner)) return false;
      if (!inUse.includes(`'${account}'`)) return true;
      rmSync(note, { force: true });
      return false;
    });
    for (const account of unused) {
      const { code } = await security(["delete-generic-password", "-s", KEYCHAIN_SERVICE, "-a", account], signal);
      if (code === 0 || code === ITEM_NOT_FOUND) rmSync(join(DOUBTFUL_ITEMS, account), { force: true });
      else if (id) left = account;
      // Nobody answers. The next one would ask again.
      if (typeof code !== "number") break;
    }
  } catch {
    // Nothing was ever noted, or another helper is doing the same.
  }
  return left;
}

function providerOf(account: string) {
  return account.slice(0, account.lastIndexOf("."));
}

function isRunning(pid: number) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

const ITEM_NOT_FOUND = 44;

function security(args: string[], signal?: AbortSignal) {
  return new Promise<{ code: unknown; said: string }>((resolve) => {
    execFile(securityTool!, args, { timeout: 60_000, signal }, (error, said) => {
      resolve({ code: error ? (error.code ?? "stopped") : 0, said: error ? "" : said });
    });
  });
}
