import { chmodSync, lstatSync, mkdirSync, unlinkSync } from "node:fs";
import net from "node:net";
import path from "node:path";

import type { AgentBeforeSettleEvent, ExtensionAPI, ExtensionContext, InputEvent } from "@earendil-works/pi-coding-agent";

import { PromptInFlight } from "../../shared/prompt_in_flight";

// Path computed by the launcher (`control_socket_path`), so the hash lives in one language.
const CONTROL_SOCKET_ENV = "_MERIDIAN_PI_CONTROL_SOCKET";
// Set by the launcher when it passes a launch prompt: bind only after that prompt starts.
const LAUNCH_PROMPT_ENV = "_MERIDIAN_PI_LAUNCH_PROMPT";
// Same limit and read timeout as the Python ControlSocketServer.
const MAX_REQUEST_BYTES = 16 * 1024 * 1024;
const REQUEST_READ_TIMEOUT_MS = 10_000;
// Pi shows it as the box's label, and sessions store it.
const MESSAGE_TYPE = "meridian-message";
const UNSUPPORTED_SOCKET_CODES = new Set(["EOPNOTSUPP", "ENOTSUP", "EPERM"]);

function formatBindError(socketPath: string, error: Error): string {
  const code = (error as NodeJS.ErrnoException).code;
  if (code && UNSUPPORTED_SOCKET_CODES.has(code)) {
    return (
      `cannot bind control socket at ${socketPath} (${error.message}); ` +
      `set MERIDIAN_HOME to a local filesystem that supports Unix domain sockets`
    );
  }
  return error.message;
}

// Every failure here is a refusal before Pi got the text, so it carries kind "refused" like
// the Python server's `_refusal`: a failure without a kind reads as maybe delivered.
type Response = { ok: true; delivery: "posted" } | { ok: false; kind: "refused"; error: string };

function refusal(error: string): Response {
  return { ok: false, kind: "refused", error };
}

function prepareSocketDirectory(directory: string): void {
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  const info = lstatSync(directory);
  if (!info.isDirectory() || info.uid !== process.getuid?.()) {
    throw new Error(`socket directory is not owned by the current user: ${directory}`);
  }
  chmodSync(directory, 0o700);
}

function unlinkIfPresent(file: string): void {
  try {
    unlinkSync(file);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
  }
}

// fatal rejects invalid UTF-8 like the Python server; ignoreBOM keeps a BOM in the
// output, so JSON.parse rejects it too.
const UTF8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

function decodeRequest(raw: Buffer): { text: string } | { error: string } {
  if (raw.length === 0) return { error: "empty request" };
  let payload: unknown;
  try {
    payload = JSON.parse(UTF8.decode(raw));
  } catch {
    return { error: "invalid JSON request" };
  }
  if (typeof payload !== "object" || payload === null || Array.isArray(payload)) {
    return { error: "request must be a JSON object" };
  }
  const { type, text } = payload as { type?: unknown; text?: unknown };
  if (typeof type !== "string") return { error: "missing request type" };
  if (type !== "user_message") return { error: `unsupported request type: ${type}` };
  if (typeof text !== "string") return { error: "user_message requires text" };
  return { text };
}

class MessageListener {
  private server: net.Server | null = null;
  private stopped = false;
  private readonly connections = new Set<net.Socket>();
  private ctx: ExtensionContext | null = null;
  private contextState: "ready" | "rewriting" | "interrupted" = "ready";
  private readonly prompt = new PromptInFlight();
  /** Messages waiting for a prompt's run to start. Their senders have no answer yet. */
  private readonly held = new Set<() => void>();

  constructor(
    private readonly pi: ExtensionAPI,
    private readonly socketPath: string,
  ) {}

  contextRewriteStarted(): void {
    this.contextState = "rewriting";
  }

  autoCompactionCancelled(): void {
    this.contextState = "interrupted";
  }

  shouldContinue(event: AgentBeforeSettleEvent, ctx: ExtensionContext): boolean {
    // Esc during retry leaves an error outcome. During auto-compaction it leaves
    // the previous reply's outcome, even when that reply completed.
    return this.contextState === "ready" && event.outcome === "completed" && leftUnread(event, ctx);
  }

  inputReceived(event: InputEvent): void {
    this.prompt.inputReceived(event);
  }

  runStarted(): void {
    this.contextState = "ready";
    this.prompt.runStarted();
    this.releaseHeld();
  }

  // A listener is single-use: Pi builds a new extension instance for every runtime.
  // onError runs once if the server fails to listen or accept.
  start(ctx: ExtensionContext, onError: (error: Error) => void): void {
    this.stopped = false;
    this.ctx = ctx;
    prepareSocketDirectory(path.dirname(this.socketPath));
    // A crash exit skips session_shutdown and leaves the file behind.
    unlinkIfPresent(this.socketPath);
    const server = net.createServer((socket) => this.serve(socket));
    let reported = false;
    server.on("error", (error) => {
      if (reported || this.stopped || this.server !== server) return;
      reported = true;
      onError(error);
    });
    this.server = server;
    server.listen(this.socketPath);
  }

  stop(): void {
    this.stopped = true;
    const server = this.server;
    this.server = null;
    // Refused by `deliver`: these never reached Pi, and their senders keep the text.
    this.releaseHeld();
    for (const socket of this.connections) socket.destroy();
    // Closing a unix server unlinks its path.
    server?.close();
    try {
      unlinkIfPresent(this.socketPath);
    } catch {
      // Best-effort cleanup if stop() raced a failed or pending bind.
    }
  }

  private serve(socket: net.Socket): void {
    this.connections.add(socket);
    socket.on("close", () => this.connections.delete(socket));
    socket.on("error", () => {});

    const chunks: Buffer[] = [];
    let size = 0;
    let finished = false;
    let received = false;
    const timer = setTimeout(
      () => finish(refusal("no request received")),
      REQUEST_READ_TIMEOUT_MS,
    );
    const finish = (response: Response): void => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      socket.end(`${JSON.stringify(response)}\n`);
    };
    const handle = (raw: Buffer): void => {
      received = true;
      const request = decodeRequest(raw);
      if ("error" in request) {
        finish(refusal(request.error));
        return;
      }
      // Holding outlasts the read timeout, and the request is complete.
      clearTimeout(timer);
      const deliver = (): void => finish(this.deliver(request.text));
      const delay = this.prompt.msLeft();
      if (!delay) return deliver();
      // A newer prompt can be in flight when this one's deadline expires. Neither
      // take its run nor extend the wait past the sender's 35 s response timeout.
      const release = (expired = false): void => {
        clearTimeout(deadline);
        this.held.delete(release);
        if (expired && this.prompt.msLeft() > 0) finish(refusal("Pi is still starting a prompt; send the message again"));
        else deliver();
      };
      const deadline = setTimeout(() => release(true), delay);
      this.held.add(release);
    };

    socket.on("data", (chunk: Buffer) => {
      if (finished || received) return;
      const newline = chunk.indexOf(0x0a);
      chunks.push(newline === -1 ? chunk : chunk.subarray(0, newline));
      size += chunks[chunks.length - 1].length;
      if (size > MAX_REQUEST_BYTES) {
        finish(refusal(`message is over the ${MAX_REQUEST_BYTES / (1024 * 1024)} MiB limit`));
      } else if (newline !== -1) {
        handle(Buffer.concat(chunks));
      }
    });
    // A client that closes after its last byte without a newline still sent a request.
    socket.on("end", () => {
      if (!finished && !received) handle(Buffer.concat(chunks));
    });
    socket.on("close", () => clearTimeout(timer));
  }

  private releaseHeld(): void {
    for (const release of this.held) release();
  }

  private deliver(text: string): Response {
    if (this.stopped || !this.ctx) return refusal("the Pi session closed before it took the message");
    const idle = this.ctx.isIdle();
    if (idle) this.contextState = "ready";
    if (this.contextState === "rewriting") {
      // Pi would start a run here, and the context it runs on is about to be replaced.
      // Auto-compaction runs inside a run, so it is not refused.
      return refusal("Pi is compacting its context or changing branches; send the message again once it finishes");
    }
    // While idle this starts a run at once, so a prompt typed next joins it. During a run it
    // must not trigger: that uses Pi's steering queue, and Esc drops custom messages from
    // that queue without a trace. Untriggered, Pi adds it to the session when the turn ends,
    // interrupted or not, and `leftUnread` keeps the run going if nothing else does.
    this.pi.sendMessage(
      { customType: MESSAGE_TYPE, content: text, display: true },
      { triggerTurn: idle },
    );
    return { ok: true, delivery: "posted" };
  }
}

/** Whether a run is about to end with a message the model has not been sent. */
function leftUnread(event: AgentBeforeSettleEvent, ctx: ExtensionContext): boolean {
  if (event.context.pendingMessages.some((message) => message.role === "custom" && message.customType === MESSAGE_TYPE)) {
    return true;
  }
  // The session, not the event's context: Pi can leave a failed reply out of the context, and
  // the message would then look unread after every failed attempt.
  const last = ctx.sessionManager.getBranch().findLast((entry) =>
    (entry.type === "message" && entry.message.role === "assistant")
    || (entry.type === "custom_message" && entry.customType === MESSAGE_TYPE));
  return last?.type === "custom_message";
}

export default function meridianMessageExtension(pi: ExtensionAPI): void {
  const socketPath = process.env[CONTROL_SOCKET_ENV]?.trim();
  if (!socketPath) return;
  const listener = new MessageListener(pi, socketPath);

  // The factory starts nothing: it also runs for invocations that never open a session.
  // /new, /resume, /fork and /reload replace the runtime (and call this factory again),
  // so each binds at its own session_start.
  // The first startup with a launch prompt binds at agent_start instead: a message that
  // started a run first would make Pi reject the launch prompt, which carries the task.
  let cancelPendingBind: (() => void) | null = null;
  const bind = (ctx: ExtensionContext): void => {
    const off = (message: string): void =>
      ctx.ui.notify(`Meridian messaging is off: ${message}`, "warning");
    try {
      listener.start(ctx, (error) => off(formatBindError(socketPath, error)));
    } catch (error) {
      off(formatBindError(socketPath, error as Error));
    }
  };

  pi.on("session_start", (event, ctx) => {
    if (ctx.mode !== "tui") return;
    if (event.reason === "startup" && process.env[LAUNCH_PROMPT_ENV]) {
      const unsubscribe = pi.on("agent_start", (_event, agentCtx) => {
        unsubscribe();
        cancelPendingBind = null;
        bind(agentCtx);
      });
      cancelPendingBind = unsubscribe;
    } else {
      bind(ctx);
    }
  });
  pi.on("input", (event) => listener.inputReceived(event));
  pi.on("agent_start", () => listener.runStarted());
  pi.on("agent_before_settle", (event, ctx) => listener.shouldContinue(event, ctx) ? { continue: true } : undefined);
  pi.on("session_before_compact", (event) => {
    if (event.reason === "manual") listener.contextRewriteStarted();
  });
  pi.on("session_compact_failed", (event) => {
    if (event.aborted && event.reason !== "manual") listener.autoCompactionCancelled();
  });
  pi.on("session_before_tree", () => listener.contextRewriteStarted());
  pi.on("session_shutdown", () => {
    cancelPendingBind?.();
    listener.stop();
  });
}
