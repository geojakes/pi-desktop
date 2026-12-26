/* Generated from protocol/schema/session-protocol.schema.json by scripts/generate.mjs. Do not edit. */

/**
 * A message from a client to a host.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ClientMessage".
 */
export type ClientMessage = HelloMessage | CommandMessage | ResumeFromMessage | AnswerMessage;
/**
 * The lowest and highest protocol versions the client speaks, inclusive.
 *
 * @minItems 2
 * @maxItems 2
 */
export type VersionRange = [number, number];
/**
 * A message from a host to a client. Record, status, dialog and dialogClosed messages are numbered: they carry `epoch` and `seq`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "HostMessage".
 */
export type HostMessage =
  | WelcomeMessage
  | RefusedMessage
  | AckMessage
  | ReplayMessage
  | CaughtUpMessage
  | ErrorMessage
  | RecordMessage
  | StatusMessage
  | DialogMessage
  | DialogClosedMessage;
/**
 * The session's state. `starting`: Pi is starting. `idle`: Pi waits for a prompt. `working`: Pi is running a prompt or compacting. `restarting`: Pi exited and the host starts it again. `stopped`: Pi was stopped on purpose (idle timeout); the next command starts it again. `failed`: Pi kept crashing and the host gave up; the next command resets the crash count and starts it again.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Status".
 */
export type Status = "starting" | "idle" | "working" | "restarting" | "stopped" | "failed";
/**
 * Lowest and highest protocol versions, inclusive. Versions start at 1.
 *
 * @minItems 2
 * @maxItems 2
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "VersionRange".
 */
export type VersionRange1 = [number, number];
/**
 * Why a command was refused, for programs. `blocked`: the host never runs this command (it would replace the session). `invalid`: the command is malformed. `unavailable`: Pi could not take the command now (it did not start in time, or the write failed); a retry can succeed. `withdrawn`: an `abort` came before Pi got this message, so Pi does not get it; the user should get its text back. The host keeps this ack, so a retry does not run the message either.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "RefusalCode".
 */
export type RefusalCode = "blocked" | "invalid" | "unavailable" | "withdrawn";
/**
 * A message from a client to a local host on the WebSocket at `GET /providers/live`. The host answers a `connect` or `disconnect` with one `connected`, `disconnected`, `cancelled` or `failed`, and does one at a time. Closing the connection cancels what is being done. Neither side may keep or log these messages: they can contain an API key.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProvidersClientMessage".
 */
export type ProvidersClientMessage =
  ConnectProviderMessage | DisconnectProviderMessage | ProviderAnswerMessage | CancelProviderMessage;
/**
 * A message from a local host to a client on the WebSocket at `GET /providers/live`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProvidersHostMessage".
 */
export type ProvidersHostMessage =
  | ProviderListMessage
  | ProviderAskMessage
  | ProviderProgressMessage
  | ProviderConnectedMessage
  | ProviderDisconnectedMessage
  | ProviderCancelledMessage
  | ProviderFailedMessage;
/**
 * The account name of the Keychain item with the old key, if it could not be deleted. The host tries again later.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "KeyLeft".
 */
export type KeyLeft = string;
/**
 * A message from a client to a local host on the WebSocket at `GET /mcp/live`, about the MCP servers that the user's Pi has everywhere, in the terminal too. The first one is `list`. The host answers each of the others with one `done`, `cancelled` or `failed`, and does one at a time. Closing the connection cancels a sign-in. Neither side may keep or log these messages: a command can contain a key.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpClientMessage".
 */
export type McpClientMessage =
  | ListMcpServersMessage
  | AddMcpServerMessage
  | RemoveMcpServerMessage
  | TurnMcpServerMessage
  | SignInMcpServerMessage
  | SignOutMcpServerMessage
  | CancelMcpMessage;
/**
 * A message from a local host to a client on the WebSocket at `GET /mcp/live`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpHostMessage".
 */
export type McpHostMessage =
  McpServersMessage | McpProgressMessage | McpDoneMessage | McpCancelledMessage | McpFailedMessage;
/**
 * What the files are compared with. `start`: the commit that was checked out when the session started. The others compare with the last commit: `startUnknown` if the host did not note that commit, `startGone` if it is not a part of the current branch any more. With `noGit` and `gitMissing` nothing is compared: the folder does not use Git, or Git is not installed.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ChangesSince".
 */
export type ChangesSince = "start" | "startUnknown" | "startGone" | "noGit" | "gitMissing";
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ChangedFileStatus".
 */
export type ChangedFileStatus = "added" | "deleted" | "modified" | "renamed";
/**
 * Why the lines of a changed file are not told. `binary`: it is not text. `large`: it, or its diff, is very large. `kind`: it became another kind of file, such as a link. `limit`: the files before it have used up what one answer can hold. `filter`: Git commits it through a filter, such as Git LFS, and the host runs none. `unknown`: Git calls it changed and does not tell how.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "NotShown".
 */
export type NotShown = "binary" | "large" | "kind" | "limit" | "filter" | "unknown";

/**
 * Messages between a client (the desktop app, pi-cloud) and a session host (pi-host, the reference host, a gateway). One JSON object per message. Pi's own RPC records travel unchanged inside `record`. This file is the source of truth; Rust and TypeScript types are generated from it.
 */
export interface PiSessionProtocol {
  client?: ClientMessage;
  host?: HostMessage;
  sessionInfo?: SessionInfo;
  sessionList?: SessionList;
  createSession?: CreateSession;
  apiError?: ApiError;
  hostInfo?: HostInfo;
  piCheck?: PiCheck;
  retired?: Retired;
  changeSession?: ChangeSession;
  folder?: Folder;
  changeFolder?: ChangeFolder;
  providersClient?: ProvidersClientMessage;
  providersHost?: ProvidersHostMessage;
  mcpClient?: McpClientMessage;
  mcpHost?: McpHostMessage;
}
/**
 * The first message on every connection. The host answers with `welcome` or `refused`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "HelloMessage".
 */
export interface HelloMessage {
  hello: Hello;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Hello".
 */
export interface Hello {
  protocol: VersionRange;
  /**
   * A stable id for this client, such as the device id. Command keys are scoped to it.
   */
  client: string;
}
/**
 * A Pi RPC command for the host to pass to Pi. The host assigns the command id and answers with `ack`. Sending the same `key` again within ten minutes returns the same ack and does not run the command twice. When Pi is stopping, starting or restarting, the host holds the command and passes it on once Pi is up. Pi gets one message at a time: the next `prompt`, `steer`, `follow_up`, `clear_queue` or `abort` waits until Pi has answered the message before, for at most two seconds. A message also waits until Pi has answered every `abort` before it, which it does once it has stopped, for at most 30 seconds. An `abort` takes back the messages of all clients that still wait in the host, and cancels the open dialogs. `abort` and `clear_queue` never start Pi. If Pi begins or queues a message only after the abort, the host sends `clear_queue` and `abort` again, with ids that begin with `host-`; clients then give their users back what the response to that `clear_queue` lists.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "CommandMessage".
 */
export interface CommandMessage {
  command: PiCommand;
  /**
   * A client-chosen key that makes retries safe.
   */
  key: string;
}
/**
 * A command as documented in Pi's rpc-commands.md, with a string `type` and without `id`: the host sets it. Hosts refuse commands that replace the session under them (`new_session`, `switch_session`, `fork`, `clone`), and commands with no `type` or with an `id`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "PiCommand".
 */
export interface PiCommand {
  type: string;
  [k: string]: unknown;
}
/**
 * Asks the host to replay the journal and then send live messages. Until a client sends this, the host sends it no numbered messages. The host always answers with `replay`, then the replayed numbered messages, then any open dialogs again, then `caughtUp`. A client with no cache sends the journal id from `welcome`, epoch 0 and seq 0.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ResumeFromMessage".
 */
export interface ResumeFromMessage {
  resumeFrom: ResumeFrom;
}
/**
 * The last numbered message the client has, and the journal it came from.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ResumeFrom".
 */
export interface ResumeFrom {
  /**
   * The journal id the client's cache came from (`welcome.journal`).
   */
  journal: string;
  epoch: number;
  seq: number;
}
/**
 * An answer to an open dialog. The first answer wins; the host then sends `dialogClosed` to every client.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "AnswerMessage".
 */
export interface AnswerMessage {
  answer: Answer;
}
/**
 * The answer to an open dialog. A confirm dialog needs `confirmed` or `cancelled`; select, input and editor need `value` or `cancelled`; a select `value` must be one of the dialog's options. The host answers an invalid or late answer with `error` and leaves the dialog as it was.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Answer".
 */
export interface Answer {
  /**
   * The host's dialog id.
   */
  dialog: string;
  /**
   * The chosen option (select) or entered text (input, editor).
   */
  value?: string;
  /**
   * The answer to a confirm dialog.
   */
  confirmed?: boolean;
  /**
   * Dismisses the dialog.
   */
  cancelled?: boolean;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "WelcomeMessage".
 */
export interface WelcomeMessage {
  welcome: Welcome;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Welcome".
 */
export interface Welcome {
  /**
   * The protocol version the host chose.
   */
  protocol: number;
  /**
   * The host program and version, such as `reference-host 0.1.0`.
   */
  host: string;
  /**
   * The id of this session's journal: random, made when the journal is created, kept across host restarts and new epochs. A new journal always gets a new id. Clients compare it for equality only; when it differs from the id their cache came from, they drop the cache and resume from seq 0.
   */
  journal: string;
  /**
   * Pi's version, when known.
   */
  pi?: string | null;
  /**
   * The current epoch. It goes up every time Pi is started again.
   */
  epoch: number;
  /**
   * The sequence number of the latest numbered message.
   */
  seq: number;
  status: Status;
  /**
   * Dialogs waiting for an answer. They are also sent again after the replay that `resumeFrom` asks for, with their original `epoch` and `seq`, which can be lower than the resume position.
   */
  openDialogs: string[];
}
/**
 * The host speaks none of the client's protocol versions. It closes the connection after this.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "RefusedMessage".
 */
export interface RefusedMessage {
  refused: Refused;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Refused".
 */
export interface Refused {
  reason: string;
  supported: VersionRange1;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "AckMessage".
 */
export interface AckMessage {
  ack: Ack;
}
/**
 * The host received a command. With `id`, the command went to Pi with that id; Pi's response record carries it. With `error` and `code`, the host refused the command and Pi never saw it. The host sends the ack before any numbered message that the command causes, so a client always knows a command's id before it sees Pi's response. A repeated key within ten minutes gets the first ack again, except after an `unavailable` refusal, which the host does not remember: retrying with the same key is safe and may succeed. `epoch` and `seq` say after which numbered message the command went to Pi. If Pi stopped after that, and neither Pi's response nor a turn for the command follows, the command is lost: the host does not repeat it.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Ack".
 */
export interface Ack {
  key: string;
  id?: string;
  /**
   * Why the host refused the command, for people.
   */
  error?: string;
  code?: RefusalCode;
  /**
   * With `id`: the epoch of the Pi that got the command. A repeated ack still names the first one.
   */
  epoch?: number;
  /**
   * With `id`: the latest numbered message when Pi got the command.
   */
  seq?: number;
}
/**
 * The first answer to `resumeFrom`. The numbered messages that follow start at `from`, or at the next seq the journal still has. With `reset`, the client's cache came from another journal or a position this host cannot place: the client drops everything it cached before applying the replay. In every case the client drops cached messages with seq >= `from`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ReplayMessage".
 */
export interface ReplayMessage {
  replay: {
    from: number;
    reset: boolean;
  };
}
/**
 * Sent after the replay (and the open dialogs) that `resumeFrom` asked for, also when there was nothing to replay. Messages after it are live. It carries the position of the latest numbered message.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "CaughtUpMessage".
 */
export interface CaughtUpMessage {
  caughtUp: Position;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Position".
 */
export interface Position {
  epoch: number;
  seq: number;
}
/**
 * The client sent something the host cannot use, such as invalid JSON or a message before `hello`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ErrorMessage".
 */
export interface ErrorMessage {
  error: {
    message: string;
  };
}
/**
 * A record from Pi.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "RecordMessage".
 */
export interface RecordMessage {
  /**
   * Goes up every time Pi is started again for this session.
   */
  epoch: number;
  /**
   * The message's sequence number, starting at 1: one higher than the one before, across epochs. Numbered messages are written to the journal before they are sent.
   */
  seq: number;
  record: PiRecord;
  prompt?: HandledPrompt;
}
/**
 * One record from Pi's stdout, unchanged, with a string `type`: a `response`, a session event, or a fire-and-forget `extension_ui_request` (notify, setStatus, setWidget, setTitle, set_editor_text). Dialog requests become `dialog` messages instead.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "PiRecord".
 */
export interface PiRecord {
  type: string;
  [k: string]: unknown;
}
/**
 * Only with a response that says `handled`: the prompt it answers, such as an extension's slash command. It does not become a message of the conversation, so nothing else says that the user sent it. A client shows it after the last message at or before `seq`: the response comes only after everything the command did.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "HandledPrompt".
 */
export interface HandledPrompt {
  text: string;
  /**
   * The `seq` of the prompt's ack.
   */
  seq: number;
}
/**
 * The session state changed.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "StatusMessage".
 */
export interface StatusMessage {
  /**
   * Goes up every time Pi is started again for this session.
   */
  epoch: number;
  /**
   * The message's sequence number, starting at 1: one higher than the one before, across epochs. Numbered messages are written to the journal before they are sent.
   */
  seq: number;
  status: Status;
  /**
   * Why, on `failed` and `restarting`: for example that Pi was not found, that the folder is gone, or the last lines Pi wrote to stderr. For people to read, and at most about 2000 characters, since it is kept in the journal.
   */
  reason?: string;
}
/**
 * A dialog opened and waits for an answer.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "DialogMessage".
 */
export interface DialogMessage {
  /**
   * Goes up every time Pi is started again for this session.
   */
  epoch: number;
  /**
   * The message's sequence number, starting at 1: one higher than the one before, across epochs. Numbered messages are written to the journal before they are sent.
   */
  seq: number;
  dialog: Dialog;
}
/**
 * A question from a Pi extension that waits for an answer (Pi's extension_ui_request with method select, confirm, input or editor). `id` is the host's id, not Pi's.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Dialog".
 */
export interface Dialog {
  id: string;
  method: "select" | "confirm" | "input" | "editor";
  title: string;
  message?: string;
  options?: string[];
  placeholder?: string;
  prefill?: string;
  /**
   * Milliseconds after which Pi answers by itself.
   */
  timeout?: number;
}
/**
 * A dialog closed. Clients remove it.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "DialogClosedMessage".
 */
export interface DialogClosedMessage {
  /**
   * Goes up every time Pi is started again for this session.
   */
  epoch: number;
  /**
   * The message's sequence number, starting at 1: one higher than the one before, across epochs. Numbered messages are written to the journal before they are sent.
   */
  seq: number;
  dialogClosed: DialogClosed;
}
/**
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "DialogClosed".
 */
export interface DialogClosed {
  id: string;
  /**
   * `answered`: a client answered. `timedOut`: the dialog's own timeout passed. `unattended`: nobody answered, and no client was connected to the host for 30 minutes, so the host declined it. `withdrawn`: Pi closed it without an answer. `cancelled`: the host cancelled it, for example because a client sent `abort`. `piExited`: Pi exited while the dialog was open. `stopped`: the session stopped.
   */
  reason: "answered" | "timedOut" | "unattended" | "withdrawn" | "cancelled" | "piExited" | "stopped";
  /**
   * For `answered`: what the client chose. Text typed into an input or editor dialog is left out, because it can be a password or a key and the journal is kept on disk.
   */
  answer?: GivenAnswer;
}
/**
 * One of the three is set.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "GivenAnswer".
 */
export interface GivenAnswer {
  /**
   * The answer to a confirm dialog.
   */
  confirmed?: boolean;
  /**
   * The chosen option of a select dialog.
   */
  value?: string;
  cancelled?: boolean;
}
/**
 * One session in the session API. Clients ignore fields they do not know, here and in every other answer of the API.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "SessionInfo".
 */
export interface SessionInfo {
  /**
   * The session's id, used in the API's paths.
   */
  id: string;
  workspace: Workspace;
  /**
   * Unix time in milliseconds.
   */
  createdAt: number;
  /**
   * When the session last changed state, as Unix time in milliseconds.
   */
  updatedAt: number;
  status: Status;
  /**
   * A dialog waits for an answer, or one was declined as `unattended` and no client has opened the session since.
   */
  needsInput: boolean;
  /**
   * The name the user gave the session, else the one an extension gave it, else the first line of the first prompt. Not there before the first prompt.
   */
  title?: string;
  /**
   * Set aside: its commands are refused with `unavailable` until it is restored.
   */
  archived?: boolean;
  /**
   * The id of the model provider that Pi uses for the session. Not there before Pi has told.
   */
  provider?: string;
  forkedFrom?: ForkedFrom;
  /**
   * Pi's last turn ended before its work was done, because of an error, such as a key that the provider refuses, or because Pi stopped. Only of turns since the host started.
   */
  lastTurnFailed?: boolean;
}
/**
 * Where a session works. On a device: a folder. (A gateway will use an environment and its repositories instead.)
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Workspace".
 */
export interface Workspace {
  /**
   * An existing folder on the host, as an absolute path.
   */
  folder: string;
}
/**
 * The session that this one began as a copy of. It may be gone.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ForkedFrom".
 */
export interface ForkedFrom {
  /**
   * Its id.
   */
  session: string;
  /**
   * The last message in this session's journal that was copied. What comes after it is this session's own.
   */
  at: Position;
}
/**
 * The answer to `GET /sessions`, and each message of the WebSocket at `GET /sessions/live`: all sessions, also archived ones, the most recently changed first. The WebSocket sends it on connecting and after changes, at most once a second. Each message is complete.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "SessionList".
 */
export interface SessionList {
  sessions: SessionInfo[];
  /**
   * Local hosts only: the folders in the sidebar, by path.
   */
  folders?: Folder[];
}
/**
 * A folder in the sidebar of a local host.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Folder".
 */
export interface Folder {
  path: string;
  /**
   * It is not there any more. Its sessions can be read, but their commands are refused.
   */
  missing?: boolean;
  /**
   * The user's answer to the trust question, if they gave one in the app.
   */
  trust?: boolean;
}
/**
 * The body of `POST /sessions`, which starts a session and answers 201 with its SessionInfo.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "CreateSession".
 */
export interface CreateSession {
  /**
   * Chosen by the client. A request with the key of an earlier one returns the session that one made, so a request can be repeated safely when its answer was lost.
   */
  key: string;
  workspace: Workspace;
  /**
   * The user's answer to the trust question: whether Pi may load the settings, extensions and skills that the folder brings along. The host remembers it for the folder. Without it, the host answers 409 `trustNeeded` if somebody has to decide.
   */
  trust?: boolean;
}
/**
 * The body of every answer of the session API with a status of 400 or more.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ApiError".
 */
export interface ApiError {
  error: ApiProblem;
}
/**
 * What went wrong.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ApiProblem".
 */
export interface ApiProblem {
  /**
   * `invalid`: the request makes no sense, such as a folder that does not exist. `notFound`: no such session or path. `trustNeeded`: ask the user whether to trust the folder and send the request again with `trust`. `internal`: the host could not do it. Clients treat a code they do not know as a plain error.
   */
  code: string;
  /**
   * For people to read.
   */
  message: string;
  /**
   * With `trustNeeded`: the files and folders that Pi loads only when it trusts the folder.
   */
  resources?: string[];
}
/**
 * The answer to `GET /host` of a host on the user's own device.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "HostInfo".
 */
export interface HostInfo {
  /**
   * The host program and version.
   */
  host: string;
  /**
   * Identifies the program file that runs. Compared for equality only.
   */
  build: string;
  protocol: VersionRange1;
}
/**
 * The answer to `GET /host/pi`, and what `pi-host check` prints: which Pi the host runs and whether that works. With `?refresh=1` the host first reads the user's shell environment again.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "PiCheck".
 */
export interface PiCheck {
  ok: boolean;
  /**
   * The Pi program.
   */
  pi?: string;
  version?: string;
  /**
   * Why Pi does not work, for people to read.
   */
  problem?: string;
  supported: PiVersions;
}
/**
 * The Pi versions this host was built for.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "PiVersions".
 */
export interface PiVersions {
  from: string;
  before: string;
}
/**
 * The answer to `POST /host/retire`, which asks the host to exit so that a newer one can take its place.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Retired".
 */
export interface Retired {
  /**
   * False if a session is working or waits for an answer. The host then carries on.
   */
  retired: boolean;
}
/**
 * The body of `PATCH /sessions/{id}`, which answers with the changed SessionInfo.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ChangeSession".
 */
export interface ChangeSession {
  /**
   * The user's name for the session. Empty: back to the automatic one.
   */
  title?: string;
  /**
   * True stops the session's Pi and sets the session aside. False restores it, and its folder to the list.
   */
  archived?: boolean;
  /**
   * With `archived: false`: as in CreateSession, for a folder that was removed from the list. Without it, the host can answer 409 `trustNeeded`.
   */
  trust?: boolean;
}
/**
 * The body of `POST /folders` (list a folder), `PATCH /folders` (change the trust answer) and `DELETE /folders` (take it off the list, forget the trust answer and archive its sessions). Files in the folder are never touched. The first two answer with the Folder.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ChangeFolder".
 */
export interface ChangeFolder {
  path: string;
  /**
   * For `PATCH`. An idle Pi is stopped, so that the answer counts from its next start; a busy one keeps going.
   */
  trust?: boolean;
}
/**
 * Saves a sign-in for every Pi of this user, in place of what was saved for the provider before. With `key`, the host asks for an API key and checks it with one small paid request. With `account`, it leads the user through the provider's own sign-in.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ConnectProviderMessage".
 */
export interface ConnectProviderMessage {
  connect: ProviderConnect;
}
/**
 * See ConnectProviderMessage.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderConnect".
 */
export interface ProviderConnect {
  /**
   * Pi's id for it.
   */
  provider: string;
  with?: "key" | "account";
}
/**
 * Removes the provider's saved sign-in, for every Pi of this user. It is not cancelled at the provider.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "DisconnectProviderMessage".
 */
export interface DisconnectProviderMessage {
  disconnect: ProviderName;
}
/**
 * Which provider.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderName".
 */
export interface ProviderName {
  /**
   * Pi's id for it.
   */
  provider: string;
}
/**
 * The user's answer to an `ask`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderAnswerMessage".
 */
export interface ProviderAnswerMessage {
  answer: ProviderAnswer;
}
/**
 * See ProviderAnswerMessage.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderAnswer".
 */
export interface ProviderAnswer {
  id: string;
  value: string;
}
/**
 * Stops what is being done. What was saved before stays.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "CancelProviderMessage".
 */
export interface CancelProviderMessage {
  cancel: {};
}
/**
 * All providers that Pi knows. Sent on connecting and after changes, also those that Pi in the terminal made. Each message is complete.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderListMessage".
 */
export interface ProviderListMessage {
  providers: Provider[];
}
/**
 * A model provider that Pi knows.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Provider".
 */
export interface Provider {
  /**
   * Pi's id for it.
   */
  id: string;
  /**
   * For people to read.
   */
  name: string;
  /**
   * Whether `connect` with a `key` works: one API key is all that the provider needs.
   */
  takesKey: boolean;
  /**
   * What a button for `connect` with an `account` says. Not there if that does not work.
   */
  accountSignIn?: string;
  /**
   * `unreadable`: a key is saved, but the command that reads it fails, because the Keychain is locked for example.
   */
  state: "notConnected" | "connected" | "unreadable";
  /**
   * Where the sign-in comes from: a saved API key, a saved account sign-in, an environment variable, or Pi's `models.json`. Only the first two can be removed.
   */
  from?: "key" | "account" | "environment" | "settings";
  /**
   * With `from: environment`: the variable.
   */
  variable?: string;
  /**
   * Where the provider hands out API keys.
   */
  keyPage?: string;
  /**
   * When the saved sign-in was last changed or removed, as Unix time in milliseconds. For an account, also when Pi renewed its token. If that was not by this host, it can be a little later than the change. Absent if nothing was ever saved.
   */
  changedAt?: number;
}
/**
 * A question to the user. It is withdrawn if anything else but the list comes before the answer.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderAskMessage".
 */
export interface ProviderAskMessage {
  ask: ProviderAsk;
}
/**
 * See ProviderAskMessage.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderAsk".
 */
export interface ProviderAsk {
  /**
   * Names the question in the `answer`.
   */
  id: string;
  /**
   * For people to read.
   */
  message: string;
  /**
   * `secret`: what is typed must not be shown. `text`: the answer can be empty. `choice`: the answer is the id of an option. `code`: an answer is only needed if the browser cannot come back to the host by itself; it is the address of the page where it ended.
   */
  kind?: "secret" | "text" | "choice" | "code";
  placeholder?: string;
  /**
   * With `kind: choice`.
   */
  options?: {
    id: string;
    /**
     * For people to read.
     */
    label: string;
  }[];
}
/**
 * What the host does now.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderProgressMessage".
 */
export interface ProviderProgressMessage {
  /**
   * See ProviderProgressMessage.
   */
  progress: {
    /**
     * For people to read.
     */
    message: string;
    /**
     * A page where the user goes on, with `http` or `https`. Without a `code`, the client opens it once.
     */
    url?: string;
    /**
     * What the user has to enter on that page.
     */
    code?: string;
  };
}
/**
 * The sign-in is saved.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderConnectedMessage".
 */
export interface ProviderConnectedMessage {
  connected: ProviderConnected;
}
/**
 * See ProviderConnectedMessage.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderConnected".
 */
export interface ProviderConnected {
  provider: string;
  /**
   * Why the provider did not say whether the key is right.
   */
  notChecked?: string;
  keyLeft?: KeyLeft;
  /**
   * The key is right, but the account cannot pay: what the provider said.
   */
  noCredit?: string;
}
/**
 * The sign-in is removed. The provider can still be connected, by a variable for example: see the list.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderDisconnectedMessage".
 */
export interface ProviderDisconnectedMessage {
  disconnected: ProviderDisconnected;
}
/**
 * See ProviderDisconnectedMessage.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderDisconnected".
 */
export interface ProviderDisconnected {
  provider: string;
  keyLeft?: KeyLeft;
}
/**
 * Nothing was changed.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderCancelledMessage".
 */
export interface ProviderCancelledMessage {
  cancelled: ProviderName;
}
/**
 * It did not work, and what was saved before is still there.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderFailedMessage".
 */
export interface ProviderFailedMessage {
  failed: ProviderFailed;
}
/**
 * See ProviderFailedMessage.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ProviderFailed".
 */
export interface ProviderFailed {
  /**
   * Not there if the list could not be made.
   */
  provider?: string;
  /**
   * For people to read.
   */
  message: string;
  /**
   * The provider says that the key is wrong. It was not saved.
   */
  refused?: boolean;
}
/**
 * Connects to all servers to see how they are. This runs the programs of those with a command. The list comes at once, and again when more is known.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ListMcpServersMessage".
 */
export interface ListMcpServersMessage {
  /**
   * See ListMcpServersMessage.
   */
  list: {
    /**
     * Also list the servers that this project brings along, if the user trusts it.
     */
    folder?: string;
  };
}
/**
 * Saves a server. It fails if there is one of that name. The user has agreed to run the command.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "AddMcpServerMessage".
 */
export interface AddMcpServerMessage {
  add: NewMcpServer;
}
/**
 * Has a `url` or a `command`.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "NewMcpServer".
 */
export interface NewMcpServer {
  /**
   * Letters, digits, `_` and `-`.
   */
  name: string;
  /**
   * Of a server that speaks streamable HTTP.
   */
  url?: string;
  /**
   * One program, without its arguments. It is not run by a shell.
   */
  command?: string;
  args?: string[];
  /**
   * With `url`: sent as `Authorization: Bearer …`. Like the values of `headers` and `env`, it is kept in the Keychain of a Mac, and the host never tells it again.
   */
  token?: string;
  /**
   * With `url`.
   */
  headers?: {
    [k: string]: string;
  };
  /**
   * With `command`: variables for it.
   */
  env?: {
    [k: string]: string;
  };
}
/**
 * Removes a server and its sign-in.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "RemoveMcpServerMessage".
 */
export interface RemoveMcpServerMessage {
  remove: McpServerName;
}
/**
 * Which server.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpServerName".
 */
export interface McpServerName {
  name: string;
}
/**
 * Turns a server on or off.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "TurnMcpServerMessage".
 */
export interface TurnMcpServerMessage {
  /**
   * See TurnMcpServerMessage.
   */
  turn: {
    name: string;
    on: boolean;
  };
}
/**
 * Signs in to a server. The host's Pi opens the browser.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "SignInMcpServerMessage".
 */
export interface SignInMcpServerMessage {
  signIn: McpServerName;
}
/**
 * Deletes the sign-in for a server.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "SignOutMcpServerMessage".
 */
export interface SignOutMcpServerMessage {
  signOut: McpServerName;
}
/**
 * Stops a sign-in.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "CancelMcpMessage".
 */
export interface CancelMcpMessage {
  cancel: {};
}
/**
 * All servers. Each message is complete.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpServersMessage".
 */
export interface McpServersMessage {
  servers: McpServer[];
  /**
   * Entries that Pi cannot use, for people to read.
   */
  problems?: string[];
}
/**
 * An MCP server in Pi's settings.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpServer".
 */
export interface McpServer {
  name: string;
  /**
   * Its URL, or its command with the arguments.
   */
  target: string;
  /**
   * `unknown`: only a session can tell.
   */
  state: "checking" | "connected" | "needsSignIn" | "failed" | "off" | "unknown";
  /**
   * With `connected`: their names.
   */
  tools?: string[];
  /**
   * With `failed`: why, for people to read.
   */
  error?: string;
  /**
   * The project brings it along. It cannot be changed here.
   */
  fromProject?: boolean;
  /**
   * A sign-in is saved, which can be deleted.
   */
  signedIn?: boolean;
}
/**
 * The user has to go on in the browser.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpProgressMessage".
 */
export interface McpProgressMessage {
  /**
   * See McpProgressMessage.
   */
  progress: {
    /**
     * The page that is open there, with `http` or `https`.
     */
    url: string;
  };
}
/**
 * It worked. The next list shows it.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpDoneMessage".
 */
export interface McpDoneMessage {
  done: McpServerName;
}
/**
 * Nothing was changed.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpCancelledMessage".
 */
export interface McpCancelledMessage {
  cancelled: McpServerName;
}
/**
 * It did not work.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "McpFailedMessage".
 */
export interface McpFailedMessage {
  /**
   * See McpFailedMessage.
   */
  failed: {
    /**
     * Not there if it is about the list.
     */
    name?: string;
    /**
     * For people to read.
     */
    message: string;
  };
}
/**
 * The body of `POST /sessions/{id}/fork`, which makes a session that goes on from the conversation of this one, and answers 201 with its SessionInfo. Neither changes the other after that. They work in the same folder, and its files stay as they are.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ForkSession".
 */
export interface ForkSession {
  /**
   * As in CreateSession.
   */
  key: string;
  /**
   * The record with the `message_start` of a user's message. The new session has all that is before it. Without this, it has the whole conversation, for which Pi must have nothing to do: the host answers 409 `busy` otherwise.
   */
  before?: Position;
}
/**
 * The body of `POST /sessions/{id}/files`, which looks for files in the session's folder. The answer is FoundFiles.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "FindFiles".
 */
export interface FindFiles {
  /**
   * A part of the path, in any case. With an empty one, the files at the top come first.
   */
  text: string;
}
/**
 * Files and folders, without `.git` and what Git ignores.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "FoundFiles".
 */
export interface FoundFiles {
  /**
   * Paths from the session's folder with `/` between the names, the best fit first, and not more than a user would look through. A folder ends with `/`.
   */
  files: string[];
  /**
   * The folder has more in it than the host looks at.
   */
  partial?: boolean;
}
/**
 * The answer to `GET /sessions/{id}/changes`: how the files in the session's folder differ from an earlier state that Git knows. Whoever changed them. Asking changes nothing in the folder, and runs no program that the repository's own settings name.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "SessionChanges".
 */
export interface SessionChanges {
  since: ChangesSince;
  /**
   * When the session started, there were changes already that were not committed. They are among the files too. Not there if that is not known, and unless `since` is `start`.
   */
  hadChanges?: boolean;
  /**
   * There are more files than are listed.
   */
  partial?: boolean;
  /**
   * By path. Files that Git ignores are not among them.
   */
  files: ChangedFile[];
}
/**
 * A file that is not as it was.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ChangedFile".
 */
export interface ChangedFile {
  /**
   * From the session's folder, with `/` between the names. Another Git repository in the folder that is new ends with `/`.
   */
  path: string;
  /**
   * The name that a renamed file had.
   */
  oldPath?: string;
  status: ChangedFileStatus;
  /**
   * The parts of a unified diff, without the names of the file above them. Not there if no line changed, and if they are not shown.
   */
  hunks?: string;
  notShown?: NotShown;
}
