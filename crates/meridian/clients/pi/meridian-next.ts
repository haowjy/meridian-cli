// Meridian's extension inside a person's Pi. `chat.ts` decides; this says what Pi is doing, and gives Pi the text in the
// moment in which it begins the run that the text is for.
//
// Pi catches what an extension throws, shows it and goes on. A copy of this belongs to one conversation: `/new`, `/resume`,
// `/fork` and `/reload` each end it and start another.

import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { type ChildProcess, spawn } from "node:child_process";
import { Chat, lineOf } from "./chat.ts";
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

	pi.on("session_start", (_event, ctx) => {
		// Without a file nothing is ever saved, so nothing could prove that it arrived.
		if (ctx.mode !== "tui" || ctx.sessionManager.getSessionFile() === undefined) return;
		// By this a command in the agent's shell says which conversation it is from. Pi's own shell sets it, and one that
		// another extension puts in its place may not.
		process.env.PI_SESSION_ID = ctx.sessionManager.getSessionId();
		const copy = new Chat({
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
			isFree: () => ctx.isIdle() && !ctx.hasPendingMessages() && ctx.ui.getEditorText() === "",
			submit(line, offer) {
				const message = { customType: TYPE, content: line, display: false, details: { offer } };
				pi.sendMessage(message, { triggerTurn: true });
				return true;
			},
			/** Pi keeps every entry, also behind a compaction and in another branch. */
			find: (offer) => (isSaved(ctx, offer) ? "arrived" : "not_arrived"),
		});
		chat = copy;
		if (["aborted", "error"].includes(lastStop(ctx) ?? "")) copy.turnEnded(ctx.sessionManager.getSessionId(), false);
		stopListening = ctx.ui.onTerminalInput(() => {
			copy.touched();
			return undefined;
		});
		// The daemon asks about the offers of the conversation that it takes for the one on the screen.
		report(ctx, () => {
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
		if (source === "interactive" && !ctx.isIdle()) chat?.wrote();
		chat?.turnBegan();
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
		} else if (source === "interactive") {
			chat.wrote();
			offer = await chat.prompt(id);
		}
		const text = offer === undefined ? undefined : chat.insert(offer, id);
		if (offer !== undefined && text !== undefined) {
			chat.turnBegan();
			return { message: { customType: TYPE, content: text, display: true, details: { given: offer } } };
		}
		if (event.messageType === "custom" && offer !== undefined) {
			isEmpty = true;
			ctx.abort();
		} else {
			chat.turnBegan();
		}
	});

	pi.on("context", (_event, ctx) => {
		for (const offer of chat?.inserted() ?? []) if (isSaved(ctx, offer)) chat?.settle(offer, "arrived");
	});

	pi.on("agent_settled", (event, ctx) => {
		learn(ctx);
		if (!isEmpty) {
			const isByItself = !event.aborted && !["aborted", "error", undefined].includes(lastStop(ctx));
			const tokens = ctx.getContextUsage()?.tokens ?? undefined;
			chat?.turnEnded(ctx.sessionManager.getSessionId(), isByItself, tokens);
		}
		isEmpty = false;
	});

	/** What a run was given and Pi hasn't saved by its end is in nothing that is left. */
	function learn(ctx: ExtensionContext): void {
		for (const offer of chat?.inserted() ?? []) chat?.settle(offer, isSaved(ctx, offer) ? "arrived" : "not_arrived");
	}

	function report(ctx: ExtensionContext, done: () => void): void {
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
			for (const line of lines) ctx.ui.notify(JSON.parse(line).systemMessage, "warning");
			done();
		});
		child.stdin?.end(JSON.stringify({ session_id: ctx.sessionManager.getSessionId() }));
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

function isSaved(ctx: ExtensionContext, offer: string): boolean {
	const entries = ctx.sessionManager.getEntries();
	return entries.some((it) => it.type === "custom_message" && it.customType === TYPE && detail(it.details, "given") === offer);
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
