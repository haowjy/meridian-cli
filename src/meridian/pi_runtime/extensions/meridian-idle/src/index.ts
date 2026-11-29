import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

import { readBashRecords } from "../../shared/bash_records";
import { runMeridianCommand, type CommandResult } from "../../shared/meridian_cli";
import { isTrackedBackground } from "../../shared/schemas";

export type MeridianRunner = (
  args: string[],
  timeoutMs?: number,
) => Promise<CommandResult>;

type IdleStage = "push" | "warn";
type Activity = "idle" | "turn_active" | "waiting";
type ActiveStretch = {
  session: string;
  stretch: number;
  anchor: number;
};
type ArmReply = {
  stretch?: unknown;
  anchor?: unknown;
  push_at?: unknown;
  warn_at?: unknown;
  reason?: unknown;
  activity_error?: unknown;
};
type StatusRow = {
  harness?: unknown;
  session?: unknown;
  stretch?: unknown;
  anchor?: unknown;
  schedule?: unknown;
  done?: unknown;
};

const STAGES: readonly IdleStage[] = ["push", "warn"];
const MAX_TIMER_DELAY_MS = 2_147_483_647;
const EXCERPT_CHAR_CAP = 4_000;
const BACKGROUND_TASK_LIMIT = 16;
const BACKGROUND_COMMAND_CHAR_CAP = 512;

type BackgroundTask = { kind: "shell"; command: string } | { kind: "other" };

function capExcerpt(value: string): string | null {
  const capped = value.slice(0, EXCERPT_CHAR_CAP);
  return capped ? capped : null;
}

function messageText(content: unknown): string | null {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return null;
  const parts = content
    .filter((part): part is Record<string, unknown> => isRecord(part))
    .filter(part => part.type === "text" && typeof part.text === "string")
    .map(part => String(part.text));
  return parts.length > 0 ? parts.join(" ") : null;
}

export function messageExcerpts(messages: unknown): {
  user: string | null;
  assistant: string | null;
} {
  let user: string | null = null;
  let assistant: string | null = null;
  if (!Array.isArray(messages)) return { user, assistant };
  for (const message of messages) {
    if (!isRecord(message)) continue;
    const text = messageText(message.content);
    if (text === null) continue;
    if (message.role === "user") user = capExcerpt(text);
    if (message.role === "assistant") {
      assistant = capExcerpt(text);
    }
  }
  return { user, assistant };
}

async function runningBackgroundTasks(): Promise<BackgroundTask[]> {
  try {
    const file = await readBashRecords();
    return Object.values(file.records)
      .filter((record) => record.status === "running" && isTrackedBackground(record))
      .slice(0, BACKGROUND_TASK_LIMIT)
      .map((record) => record.command.length <= BACKGROUND_COMMAND_CHAR_CAP
        ? { kind: "shell", command: record.command }
        : { kind: "other" });
  } catch (error) {
    process.stderr.write(`[meridian-idle] running work unavailable: ${String(error)}\n`);
    return [];
  }
}

export class IdleRuntime {
  private enabled = false;
  private revision = 0;
  private active: ActiveStretch | null = null;
  private readonly timers = new Map<IdleStage, NodeJS.Timeout>();
  private readonly deadlines = new Map<IdleStage, number>();
  private transitionQueue: Promise<void> = Promise.resolve();
  private lastUserText: string | null = null;
  /** The last agent_end's messages: the run's excerpts, read when it settles. */
  private lastMessages: unknown = undefined;
  /** What Meridian last heard; a retry or continuation's agent_start repeats `turn_active`. */
  private reported: Activity | null = null;
  /** A run is in flight: from its agent_start until agent_settled. */
  private running = false;
  /** A `ctx.ui` prompt opened mid-run is open. Pi emits only the outermost prompt's
   * start and end, so nested prompts need no count. */
  private prompting = false;

  constructor(private readonly run: MeridianRunner = runMeridianCommand) {}

  async start(ctx: ExtensionContext): Promise<void> {
    const revision = ++this.revision;
    this.enabled = false;
    this.clearSchedule();
    this.active = null;
    this.lastUserText = null;
    this.lastMessages = undefined;
    this.reported = null;
    this.running = false;
    this.prompting = false;
    // Reported whatever the idle config says: `spawn list` shows it.
    void this.enqueueTransition(() => this.reportActivity("idle"));

    const config = await this.runJson(["idle", "config"]);
    if (revision !== this.revision || !isRecord(config) || config.enabled !== true) {
      return;
    }

    this.enabled = true;
    const rows = await this.runJson(["idle", "status", "--json"]);
    if (revision !== this.revision || !Array.isArray(rows)) {
      return;
    }
    this.restore(rows, ctx.sessionManager.getSessionId());
  }

  agentStart(): void {
    this.running = true;
    void this.enqueueTransition(() => this.reportActivity("turn_active"));
  }

  /** The run stopped on a prompt for the person. One opened between runs is not a wait:
   * the person is already there. */
  promptStart(): void {
    if (!this.running) return;
    this.prompting = true;
    void this.enqueueTransition(() => this.reportActivity("waiting"));
  }

  /** Answered or dismissed: the run goes on. A prompt the settle already closed (Esc on
   * the run) reports nothing, so a late end can't follow the run's `idle`. */
  promptEnd(): void {
    if (!this.prompting) return;
    this.prompting = false;
    void this.enqueueTransition(() => this.reportActivity("turn_active"));
  }

  agentEnd(messages: unknown): void {
    this.lastMessages = messages;
  }

  /** The run is over: no retry, compaction or queued continuation follows. An arm that
   * replies records the turn's end itself; otherwise the end is reported alone. */
  async agentSettled(ctx: ExtensionContext): Promise<void> {
    const messages = this.lastMessages;
    this.lastMessages = undefined;
    const revision = this.revision;
    this.running = false;
    this.prompting = false;
    await this.enqueueTransition(async () => {
      let ended = false;
      try {
        ended = await this.arm(ctx, messages, revision);
      } finally {
        if (!ended) await this.reportActivity("idle");
      }
    });
  }

  /** Arms the settled run's stretch; true when its reply shows the turn's end was recorded. */
  private async arm(ctx: ExtensionContext, messages: unknown, revision: number): Promise<boolean> {
    if (revision !== this.revision || !this.enabled) {
      return false;
    }

    const previous = this.active;
    const previousDeadlines = new Map(this.deadlines);
    this.clearTimers();

    const session = ctx.sessionManager.getSessionId();
    const args = [
      "idle", "arm", "--harness", "pi", "--session", session,
    ];
    const provider = ctx.model?.provider;
    if (provider) {
      args.push("--provider", provider);
    }
    const backgroundTasks = await runningBackgroundTasks();
    if (backgroundTasks.length > 0) {
      args.push(`--background-tasks=${JSON.stringify(backgroundTasks)}`);
    }
    const excerpts = messageExcerpts(messages);
    if (excerpts.user !== null) this.lastUserText = excerpts.user;
    if (this.lastUserText !== null) {
      args.push(`--user-text=${this.lastUserText}`);
    }
    if (excerpts.assistant !== null) {
      args.push(`--assistant-text=${excerpts.assistant}`);
    }

    const reply = await this.runJson(args);
    const ended = isRecord(reply) && reply.activity_error === undefined;
    if (ended) this.reported = "idle";
    if (revision !== this.revision) {
      return ended;
    }
    if (!isRecord(reply)) {
      this.restorePrevious(previous, previousDeadlines);
      return false;
    }
    this.applyArmReply(reply, session, previous, previousDeadlines);
    return ended;
  }

  input(source: string, ctx: ExtensionContext): void {
    if (!this.enabled || source !== "interactive") {
      return;
    }

    ++this.revision;
    this.clearSchedule();
    this.active = null;
    const session = ctx.sessionManager.getSessionId();
    void this.enqueueTransition(async () => {
      await this.runJson([
        "idle", "return", "--harness", "pi",
        "--session", session, "--user-prompt",
      ]);
    });
  }

  stop(): void {
    ++this.revision;
    this.enabled = false;
    this.clearSchedule();
    this.active = null;
    this.lastUserText = null;
  }

  private restore(rows: unknown[], session: string): void {
    const row = rows.find((candidate): candidate is StatusRow => (
      isRecord(candidate)
      && candidate.harness === "pi"
      && candidate.session === session
    ));
    if (!row) {
      return;
    }

    const stretch = integer(row.stretch);
    const anchor = integer(row.anchor);
    if (stretch === null || anchor === null || !isRecord(row.schedule)) {
      return;
    }

    this.active = { session, stretch, anchor };
    const done = isRecord(row.done) ? row.done : {};
    for (const stage of STAGES) {
      if (!(stage in done)) {
        this.setDeadline(stage, row.schedule[`${stage}_at`]);
      }
    }
  }

  private applyArmReply(
    reply: ArmReply,
    session: string,
    previous: ActiveStretch | null,
    previousDeadlines: Map<IdleStage, number>,
  ): void {
    const stretch = integer(reply.stretch);
    const anchor = integer(reply.anchor);
    if (stretch === null || anchor === null) {
      this.clearSchedule();
      this.active = null;
      return;
    }

    if (
      typeof reply.reason === "string"
      && previous?.stretch === stretch
      && previous.anchor === anchor
    ) {
      this.restorePrevious(previous, previousDeadlines);
      return;
    }

    this.clearSchedule();
    this.active = { session, stretch, anchor };
    for (const stage of STAGES) {
      this.setDeadline(stage, reply[`${stage}_at`]);
    }
  }

  private restorePrevious(
    previous: ActiveStretch | null,
    previousDeadlines: Map<IdleStage, number>,
  ): void {
    this.active = previous;
    this.deadlines.clear();
    for (const [stage, deadline] of previousDeadlines) {
      this.deadlines.set(stage, deadline);
      this.armTimer(stage, deadline);
    }
  }

  private setDeadline(stage: IdleStage, value: unknown): void {
    const deadline = integer(value);
    if (deadline === null) {
      return;
    }
    this.deadlines.set(stage, deadline);
    this.armTimer(stage, deadline);
  }

  private armTimer(stage: IdleStage, deadline: number): void {
    const delay = Math.min(
      MAX_TIMER_DELAY_MS,
      Math.max(0, deadline - Date.now()),
    );
    const timer = setTimeout(() => {
      if (this.deadlines.get(stage) !== deadline) {
        return;
      }
      if (Date.now() < deadline) {
        this.armTimer(stage, deadline);
        return;
      }
      this.timers.delete(stage);
      this.deadlines.delete(stage);
      const active = this.active;
      if (active) {
        void this.fire(stage, active);
      }
    }, delay);
    timer.unref();
    this.timers.set(stage, timer);
  }

  private async fire(stage: IdleStage, active: ActiveStretch): Promise<void> {
    await this.runJson([
      "idle", "fire", stage,
      "--harness", "pi",
      "--session", active.session,
      "--stretch", String(active.stretch),
      "--anchor", String(active.anchor),
    ]);
  }

  private async reportActivity(activity: Activity): Promise<void> {
    if (this.reported === activity) return;
    try {
      const result = await this.run(["idle", "activity", activity, "--harness", "pi"]);
      if (result.exitCode === 0) this.reported = activity;
    } catch {
      // The next edge reports again.
    }
  }

  private enqueueTransition(task: () => Promise<void>): Promise<void> {
    const next = this.transitionQueue.then(task).catch(() => undefined);
    this.transitionQueue = next;
    return next;
  }

  private async runJson(args: string[]): Promise<unknown> {
    try {
      const result = await this.run([...args, "--interactive"]);
      if (result.exitCode !== 0) {
        return undefined;
      }
      return JSON.parse(result.stdout);
    } catch {
      return undefined;
    }
  }

  private clearTimers(): void {
    for (const timer of this.timers.values()) {
      clearTimeout(timer);
    }
    this.timers.clear();
  }

  private clearSchedule(): void {
    this.clearTimers();
    this.deadlines.clear();
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function integer(value: unknown): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) ? value : null;
}

export function registerMeridianIdleExtension(
  pi: ExtensionAPI,
  run: MeridianRunner = runMeridianCommand,
): IdleRuntime {
  const runtime = new IdleRuntime(run);
  pi.on("session_start", async (_event, ctx) => runtime.start(ctx));
  pi.on("agent_start", () => runtime.agentStart());
  pi.on("ui_prompt_start", () => runtime.promptStart());
  pi.on("ui_prompt_end", () => runtime.promptEnd());
  pi.on("agent_end", (event) => runtime.agentEnd(event.messages));
  pi.on("agent_settled", (_event, ctx) => {
    void runtime.agentSettled(ctx);
  });
  pi.on("input", (event, ctx) => runtime.input(event.source, ctx));
  pi.on("session_shutdown", () => runtime.stop());
  return runtime;
}

export default function meridianIdleExtension(pi: ExtensionAPI): void {
  registerMeridianIdleExtension(pi);
}
