export * from "./generated.js";

/** The protocol versions this package speaks. */
export const PROTOCOL_MIN = 1;
export const PROTOCOL_MAX = 1;

/** Pi commands a host refuses, because they would replace the session under it. */
export const BLOCKED_COMMANDS = ["new_session", "switch_session", "fork", "clone"] as const;

/** Serializes one message as a JSONL line, with the trailing LF. */
export function encode(message: unknown): string {
  return JSON.stringify(message) + "\n";
}

/**
 * Splits a byte stream into lines on LF only, as the protocol requires.
 * (Node's readline also splits on U+2028 and U+2029, which are valid inside
 * JSON strings, so it must not be used.)
 */
export class LineSplitter {
  private buffer = "";
  private decoder = new TextDecoder();

  push(chunk: Uint8Array): string[] {
    this.buffer += this.decoder.decode(chunk, { stream: true });
    const lines: string[] = [];
    let i: number;
    while ((i = this.buffer.indexOf("\n")) >= 0) {
      let line = this.buffer.slice(0, i);
      this.buffer = this.buffer.slice(i + 1);
      if (line.endsWith("\r")) line = line.slice(0, -1);
      if (line.length > 0) lines.push(line);
    }
    return lines;
  }
}
