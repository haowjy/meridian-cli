// Meridian's extension inside a person's Pi. `chat.ts` decides; this says what Pi is doing, and gives Pi the text in the
// moment in which it begins the run that the text is for.
//
// Pi catches what an extension throws, shows it and goes on. A copy of this belongs to one conversation: `/new`, `/resume`,
// `/fork` and `/reload` each end it and start another.

import type { ExtensionAPI, ExtensionContext, SessionEntry } from "@earendil-works/pi-coding-agent";
import { type ChildProcess, spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import { Chat, type Cli, type Fate } from "./chat.ts";
import { MERIDIAN } from "./program.ts";

/** Python Meridian's extensions have other ones. */
const TYPE = "meridian-next";
const HOOK_LIMIT = 30_000;

export default function (pi: ExtensionAPI): void {
	let chat: Chat | undefined;
	let bridge: ChildProcess | undefined;
	let stopListening: (() => void) | undefined;
	/** Where the last prompt came from. */
	let source: string | undefined;
	/** The run is one of ours that had nothing in it any more. */
	let isEmpty = false;
	/**
	 * Pi has a line of ours that no run has begun with. While another extension handles `agent_settled` Pi puts it off,
	 * and calls itself idle all the same.
	 */
	let isPutOff = false;

	pi.on("session_start", (event, ctx) => {
		// Without a file nothing is ever saved, so nothing could prove that it arrived.
		if (ctx.mode !== "tui" || ctx.sessionManager.getSessionFile() === undefined) return;
		// By this a command in the agent's shell says which conversation it is from. Pi's own shell sets it, and one that
		// another extension puts in its place may not.
		process.env.PI_SESSION_ID = ctx.sessionManager.getSessionId();
		const cli: Cli = {
			open(heard, ended) {
				const child = start(["chat-bridge"]);
				bridge = child;
				readLines(child, heard);
				whenOver(child, ended);
				return { send: (line) => void child.stdin?.write(line) };
			},
			after(ms, run) {
				setTimeout(run, ms).unref();
			},
			isFree: () => !isPutOff && ctx.isIdle() && !ctx.hasPendingMessages() && ctx.ui.getEditorText() === "",
			submit(line, offer) {
				const message = { customType: TYPE, content: line, display: false, details: { offer } };
				isPutOff = true;
				pi.sendMessage(message, { triggerTurn: true });
				return true;
			},
			shown: () => ctx.sessionManager.getSessionId(),
			find: (offer) => find(ctx, offer),
			// A notice of Pi's would be one entry more in what scrolls away, and a status is one line of the footer.
			show(lines) {
				const { theme } = ctx.ui;
				const styled = lines.map(({ text, isFirst }) => (isFirst ? theme.fg("warning", text) : text));
				ctx.ui.setWidget(TYPE, styled.length > 0 ? styled : undefined);
			},
		};
		const copy = new Chat(cli, ctx.sessionManager.getSessionId());
		chat = copy;
		stopListening = ctx.ui.onTerminalInput(() => {
			copy.touched();
			return undefined;
		});
		// The daemon asks about the offers of the conversation that it takes for the one on the screen.
		report(ctx, event.reason, () => {
			if (chat === copy) copy.start();
		});
	});

	pi.on("session_shutdown", (_event, ctx) => {
		learn(ctx);
		chat?.stop();
		chat = undefined;
		stopListening?.();
		// With that it ends, once the daemon has what was said.
		bridge?.stdin?.end();
	});

	pi.on("input", (event, ctx) => {
		source = event.source;
		// It joins the run. One that begins a run is seen below, unless another extension takes it before.
		if (source === "interactive" && !ctx.isIdle()) chat?.wrote(ctx.sessionManager.getSessionId());
		chat?.turnBegan(ctx.sessionManager.getSessionId());
	});

	pi.on("before_agent_start", async (event, ctx) => {
		if (chat === undefined) return;
		// Whatever the last run took with it is in nothing any more.
		learn(ctx);
		isEmpty = false;
		const id = ctx.sessionManager.getSessionId();
		let offer: string | undefined;
		if (event.messageType === "custom") {
			offer = event.message.customType === TYPE ? detail(event.message.details, "offer") : undefined;
			if (offer !== undefined) isPutOff = false;
		} else if (source === "interactive") {
			chat.wrote(id);
			offer = await chat.prompt(id);
		}
		const text = offer === undefined ? undefined : chat.insert(offer, id);
		if (offer !== undefined && text !== undefined) {
			chat.turnBegan(id);
			return { message: { customType: TYPE, content: text, display: true, details: { given: offer } } };
		}
		if (event.messageType === "custom" && offer !== undefined) {
			isEmpty = true;
			ctx.abort();
		} else {
			chat.turnBegan(id);
		}
	});

	pi.on("context", (_event, ctx) => {
		for (const offer of chat?.inserted() ?? []) if (isSaved(ctx, offer)) chat?.settle(offer, "arrived");
	});

	pi.on("agent_settled", (event, ctx) => {
		learn(ctx);
		// If it came into this run after all, it did so without its text.
		isPutOff = false;
		if (!isEmpty) {
			ended(ctx, !event.aborted && !["aborted", "error", undefined].includes(lastStop(ctx)));
		}
		isEmpty = false;
	});

	// An Esc while Pi summarizes is in neither `aborted` nor the last reply. The signal comes with the key itself, so
	// before what the person had typed meanwhile, and before a run of ours that Pi summarizes for.
	pi.on("session_before_compact", (event, ctx) => endsWith(event.signal, ctx));
	pi.on("session_before_tree", (event, ctx) => endsWith(event.signal, ctx));

	pi.on("session_compact_failed", (event, ctx) => {
		// The person's own `/compact` also fails when there is nothing to do.
		if (!event.aborted && event.reason !== "manual") ended(ctx, false);
	});

	function endsWith(signal: AbortSignal, ctx: ExtensionContext): void {
		signal.addEventListener("abort", () => ended(ctx, false), { once: true });
	}

	function ended(ctx: ExtensionContext, isByItself: boolean): void {
		// Pi also stops a summary when it leaves the conversation, and its `ctx` can't be used after that.
		if (chat === undefined) return;
		const tokens = ctx.getContextUsage()?.tokens ?? undefined;
		chat.turnEnded(ctx.sessionManager.getSessionId(), isByItself, tokens);
	}

	/** What a run was given and Pi hasn't saved by its end is in nothing that is left. */
	function learn(ctx: ExtensionContext): void {
		for (const offer of chat?.inserted() ?? []) chat?.settle(offer, isSaved(ctx, offer) ? "arrived" : "not_arrived");
	}

	/** Pi's word for why the conversation came on the screen says whether the person has just begun it. */
	function report(ctx: ExtensionContext, reason: string, done: () => void): void {
		const child = start(["hook", "pi", "session-start"]);
		const limit = setTimeout(() => child.kill(), HOOK_LIMIT);
		limit.unref();
		const lines: string[] = [];
		readLines(child, (line) => lines.push(line));
		whenOver(child, (code) => {
			clearTimeout(limit);
			// The person has gone on to another conversation, which has its own copy of this.
			if (chat === undefined) return;
			if (code !== 0) {
				ctx.ui.notify("Meridian: reports don't come by themselves here, as its hook failed", "warning");
				return;
			}
			for (const line of lines) {
				const text = messageIn(line);
				if (text !== undefined) ctx.ui.notify(text, "warning");
			}
			done();
		});
		const begins = ["startup", "new", "fork"].includes(reason);
		child.stdin?.end(JSON.stringify({ session_id: ctx.sessionManager.getSessionId(), begins }));
	}
}

/** Each is a direct child of Pi's, by which the daemon knows it, and gets the chat's token by the environment alone. */
function start(args: string[]): ChildProcess {
	const child = spawn(MERIDIAN, args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
	child.unref();
	// One that has ended says so by itself.
	child.stdin?.on("error", () => {});
	return child;
}

function readLines(child: ChildProcess, heard: (line: string) => void): void {
	let partial = "";
	child.stdout?.setEncoding("utf8").on("data", (piece: string) => {
		const lines = (partial + piece).split("\n");
		partial = lines.pop() ?? "";
		lines.forEach(heard);
	});
}

function whenOver(child: ChildProcess, run: (code: number | null) => void): void {
	let isOver = false;
	const over = (code: number | null) => {
		if (!isOver) run(code);
		isOver = true;
	};
	child.on("error", () => over(null)).on("close", over);
}

/** What the hook has for the person. */
function messageIn(line: string): string | undefined {
	try {
		return detail(JSON.parse(line), "systemMessage");
	} catch {
		return undefined;
	}
}

/** Of what this copy was given itself: Pi's entries are those that it loaded, and those that it made since. */
function isSaved(ctx: ExtensionContext, offer: string): boolean {
	return ctx.sessionManager.getEntries().some((it) => isGiven(it, offer));
}

/**
 * Of what another process was given, that is dead when this is asked: it may have saved it after Pi had loaded the file.
 * Pi keeps every entry in it, also behind a compaction and in another branch.
 */
async function find(ctx: ExtensionContext, offer: string): Promise<Fate> {
	if (isSaved(ctx, offer)) return "arrived";
	const file = ctx.sessionManager.getSessionFile();
	if (file === undefined) return "unknown";
	let text;
	try {
		text = await readFile(file, "utf8");
	} catch (error) {
		// Pi makes it with the first reply.
		return detail(error, "code") === "ENOENT" ? "not_arrived" : "unknown";
	}
	const lines = text.split("\n").filter((it) => it.includes(offer));
	try {
		return lines.some((it) => isGiven(JSON.parse(it), offer)) ? "arrived" : "not_arrived";
	} catch {
		return "unknown";
	}
}

function isGiven(entry: SessionEntry, offer: string): boolean {
	return entry.type === "custom_message" && entry.customType === TYPE && detail(entry.details, "given") === offer;
}

/** Why the last reply ended. */
function lastStop(ctx: ExtensionContext): string | undefined {
	for (const entry of ctx.sessionManager.getBranch().reverse()) {
		if (entry.type === "message" && entry.message.role === "assistant") return entry.message.stopReason;
	}
	return undefined;
}

function detail(details: unknown, name: string): string | undefined {
	const value = (details as Record<string, unknown> | undefined)?.[name];
	return typeof value === "string" ? value : undefined;
}
