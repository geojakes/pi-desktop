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
  | CaughtUpMessage
  | ErrorMessage
  | RecordMessage
  | StatusMessage
  | DialogMessage
  | DialogClosedMessage;
/**
 * The session's state. `starting`: Pi is starting. `idle`: Pi waits for a prompt. `working`: Pi is running a prompt. `restarting`: Pi exited and the host starts it again. `stopped`: Pi was stopped on purpose. `failed`: Pi kept crashing and the host gave up.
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
 * Messages between a client (the desktop app, pi-cloud) and a session host (pi-host, the reference host, a gateway). One JSON object per message. Pi's own RPC records travel unchanged inside `record`. This file is the source of truth; Rust and TypeScript types are generated from it.
 */
export interface PiSessionProtocol {
  client?: ClientMessage;
  host?: HostMessage;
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
 * A Pi RPC command for the host to pass to Pi. The host assigns the command id and answers with `ack`. Sending the same `key` again within ten minutes returns the same ack and does not run the command twice.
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
 * Asks the host to send every numbered message after `seq`, then live ones. Until a client sends this, the host sends it no numbered messages. `seq` 0 means from the start of the journal.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "ResumeFromMessage".
 */
export interface ResumeFromMessage {
  resumeFrom: Position;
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
 * An answer to an open dialog. The first answer wins; the host then sends `dialogClosed` to every client.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "AnswerMessage".
 */
export interface AnswerMessage {
  answer: Answer;
}
/**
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
   * Dialogs waiting for an answer. They are also sent again, numbered, after `resumeFrom`.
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
 * The host received a command. With `id`, the command went to Pi with that id; Pi's response record carries it. With `error`, the host refused the command and Pi never saw it.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "Ack".
 */
export interface Ack {
  key: string;
  id?: string;
  error?: string;
}
/**
 * Sent once after the replay that `resumeFrom` asked for. Messages after it are live.
 *
 * This interface was referenced by `PiSessionProtocol`'s JSON-Schema
 * via the `definition` "CaughtUpMessage".
 */
export interface CaughtUpMessage {
  caughtUp: Position;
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
   * `answered`: a client answered. `piExited`: Pi exited while the dialog was open. `stopped`: the session stopped.
   */
  reason: "answered" | "piExited" | "stopped";
}
