// Meridian's plugin inside a person's Claude. `chat.ts` decides; this says what Claude is doing, and puts the text in the
// row that Claude is about to store.
//
// Claude skips a hook that throws and goes on with what is beneath it. So nothing here may come after `next` that could
// throw, and the person's prompt gets there either way.
//
// Our line is known by who sent it, never by its text: the person may write the same, and gets it answered.
//
// Claude refuses a module in which `$` is anything but the beginning of a call: it can't be passed or kept.

import type { Register } from "claude-code";
import { Chat, type Cli, type Line, NOTHING, fill, lineOf, proofOf } from "./chat.ts";
import { MERIDIAN } from "./program.ts";

/** This plugin's, in `plugin.json`: what it submits is from that. */
const NAME = "meridian-next";
/** Where the person's own prompts come from. */
const PERSONS = ["composer", "bridge"];

export const register: Register = (on) => {
	let chat: Chat | undefined;
	/** By which way the turn's last row came. After a refused permission that is a note. */
	let door = "";
	/** The last prompt is one of ours, and the turn that begins next is its. */
	let ours: { isEmpty: boolean } | undefined;
	/** The turn of ours that had nothing in it any more. */
	let empty: string | undefined;
	/** What stands above the box. No row of the conversation has it. */
	let shown: Line[] = [];

	on("session.start", async ($, e, next) => {
		const started = await next(e);
		if (chat === undefined && e.isInteractive) {
			const cli: Cli = {
				open(heard, ended) {
					const child = $.process.open({ argv: [MERIDIAN, "chat-bridge"] });
					const read = async () => {
						const { token } = await child;
						let partial = "";
						for (;;) {
							const piece = await $.process.read({ token });
							if ("exit" in piece) return;
							if (piece.stream !== "stdout" || !("text" in piece)) continue;
							const lines = (partial + piece.text).split("\n");
							partial = lines.pop() ?? "";
							lines.forEach(heard);
						}
					};
					void read().then(ended, ended);
					return {
						send(text) {
							// One that has ended is started again, and what counts is said again then.
							void child.then(({ token }) => $.process.send({ token, text })).catch(() => {});
						},
					};
				},
				after(ms, run) {
					$.clock.after(ms, run);
				},
				async isFree() {
					const [box, session] = await Promise.all([$.prompt.read(), $.session.info()]);
					return box.text === "" && session.state?.status === "idle";
				},
				async submit(line) {
					return (await $.prompt.submit({ text: line })).drop === undefined;
				},
				shown: () => $.session.id(),
				/** A compaction may hide its row, and another process may have saved it, so one that isn't there may have been. */
				async find(offer) {
					// Only by these has it what went along with a prompt.
					const messages = await $.session.messages({ as: "api" });
					const blocks = messages.filter((it) => it.role === "user").flatMap((it) => it.content);
					const texts = blocks.map((it) => (it.type === "text" ? String(it.text) : ""));
					const isThere = texts.some((it) => it.split("\n").includes(proofOf(offer)));
					return isThere ? "arrived" : "unknown";
				},
				show(lines) {
					shown = lines;
					$.ui.invalidate("ui.render");
				},
			};
			chat = new Chat(cli, await $.session.id());
			chat.start();
		}
		return started;
	});

	// A toast would be gone before the person is back, and without a button nothing here takes a key.
	on("ui.render", { component: "AbovePrompt" }, ($, e, next) => {
		if (shown.length === 0) return next(e);
		const { Box, Text } = $.ui.resolve(e);
		const children = shown.map(({ text, isFirst }) => Text({ color: isFirst ? "warning" : undefined, children: text }));
		return Box({ flexDirection: "column", children });
	});

	on("session.end", ($, e, next) => {
		if (e.reason === "unload") chat?.stop();
		else chat?.switched();
		return next(e);
	});

	// A key or a paste of the person's. The other event is for every change that this one doesn't carry.
	on("prompt.edit", ($, e, next) => {
		chat?.touched();
		return next(e);
	});

	on("prompt.change", ($, e, next) => {
		chat?.touched();
		return next(e);
	});

	on("prompt.submit", async ($, e, next) => {
		if (chat === undefined || !PERSONS.includes(e.origin.kind)) return next(e);
		const id = await $.session.id();
		const given = chat.prompt(id);
		chat.wrote(id);
		const offer = await given;
		const entered = await next(offer === undefined ? e : { ...e, context: [...(e.context ?? []), lineOf(offer)] });
		// A hook refused it, and it wasn't sent during a turn.
		if (entered.drop !== undefined && e.turnId === undefined) chat.waits(id);
		return entered;
	});

	on("session.append", async ($, e, next) => {
		if (chat === undefined || e.agentId !== undefined) return next(e);
		if (e.door === "response") for (const offer of chat.inserted()) chat.settle(offer, "arrived");
		if (["response", "tool-result", "note"].includes(e.door)) {
			door = e.door;
			// It has joined a turn instead.
			ours = undefined;
		}
		const { origin } = e;
		const isPrompt = e.door === "prompt";
		// It may have waited behind a turn that was stopped after it was sent.
		if (isPrompt && PERSONS.includes(origin.kind)) chat.wrote(await $.session.id());
		const isPlugins = origin.kind === "plugin";
		const isOurs = isPrompt && isPlugins && "name" in origin && origin.name === NAME;
		if (isPrompt) ours = isOurs ? { isEmpty: true } : undefined;
		// What went along with a prompt. Other plugins' texts may be in the same row.
		const isAlong = e.door === "hook-context" && isPlugins && "event" in origin && origin.event === "prompt.submit";
		if (!isOurs && !isAlong) return next(e);
		const id = await $.session.id();
		const held = chat;
		const give = (offer: string) => {
			if (isAlong && !held.knows(offer)) return undefined;
			const text = held.insert(offer, id);
			if (text !== undefined && ours !== undefined) ours.isEmpty = false;
			return text ?? NOTHING;
		};
		const content = e.message.content.map((it) => (it.type === "text" ? { ...it, text: fill(String(it.text), give) } : it));
		return next({ ...e, message: { ...e.message, content } });
	});

	on("turn.start", async ($, e, next) => {
		if (chat === undefined || e.agentId !== undefined) return next(e);
		door = "";
		const isEmpty = ours?.isEmpty === true;
		ours = undefined;
		empty = isEmpty ? e.turnId : undefined;
		if (!isEmpty) {
			chat.turnBegan(await $.session.id());
		} else {
			// It may have ended by itself.
			await $.turn.abort({ turnId: e.turnId }).catch(() => {});
		}
		return next(e);
	});

	on("turn.step", async function* ($, e, next) {
		if (empty !== undefined && empty === e.turnId) {
			const { turnId, index } = e;
			return { turnId, index, answer: "", toolUses: [], stopReason: null, usage: null };
		}
		return yield* next(e);
	});

	on("turn.complete", async ($, e, next) => {
		if (chat === undefined || e.agentId !== undefined) return next(e);
		for (const offer of chat.inserted()) chat.settle(offer, "arrived");
		// One of ours that had nothing for the model changes nothing.
		if (empty !== e.turnId) {
			const [id, usage] = await Promise.all([$.session.id(), $.session.usage()]);
			chat.turnEnded(id, e.reason === "answer" && door === "response", usage.context.tokens);
		}
		empty = undefined;
		return next(e);
	});
};
