// Meridian's plugin inside a person's Claude. `chat.ts` decides; this says what Claude is doing, and puts the text in the
// row that Claude is about to store.
//
// Claude skips a hook that throws and goes on with what is beneath it. So nothing here may come after `next` that could
// throw, and the person's prompt gets there either way.
//
// Claude refuses a module in which `$` is anything but the beginning of a call: it can't be passed or kept.

import type { Register } from "claude-code";
import { Chat, NOTHING, lineOf, offerIn, proofOf } from "./chat.ts";
import { MERIDIAN } from "./program.ts";

/** Where the person's own prompts come from. */
const PERSONS = ["composer", "bridge"];
/** Claude's last row of a turn that the person stopped, by Esc or by a "no". */
const STOPPED = "[Request interrupted by user";

export const register: Register = (on) => {
	let chat: Chat | undefined;
	/** By which way the turn's last row came. After a refused permission that is a note. */
	let door = "";
	/** The turn that begins with our line. */
	let ours: { turnId: string; offer: string } | undefined;

	on("session.start", async ($, e, next) => {
		const started = await next(e);
		if (chat === undefined && e.isInteractive) {
			chat = new Chat({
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
				/** A compaction may hide its row, so one that isn't there may have been. */
				async find(offer) {
					const messages = await $.session.messages();
					return messages.some((it) => it.text.includes(proofOf(offer))) ? "arrived" : "unknown";
				},
			});
			chat.start();
		}
		if (chat !== undefined && e.isInteractive) {
			const opened = chat;
			const readEnd = async () => {
				const [id, rows] = await Promise.all([$.session.id(), $.session.messages({ last: 5 })]);
				// Claude puts a reply of its own behind it when it opens the conversation.
				if (rows.findLast((it) => it.role === "user")?.text.startsWith(STOPPED)) opened.turnEnded(id, false);
			};
			void readEnd().catch(() => {});
		}
		return started;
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
		chat.wrote();
		const offer = await chat.prompt(await $.session.id());
		return next(offer === undefined ? e : { ...e, context: [...(e.context ?? []), lineOf(offer)] });
	});

	on("session.append", async ($, e, next) => {
		if (chat === undefined || e.agentId !== undefined) return next(e);
		if (e.door === "response") for (const offer of chat.inserted()) chat.settle(offer, "arrived");
		if (["response", "tool-result", "note"].includes(e.door)) door = e.door;
		// It may have waited behind a turn that was stopped after it was sent.
		if (e.door === "prompt" && PERSONS.includes(e.origin.kind)) chat.wrote();
		// Never in what the person wrote, whatever that says.
		const isSubmitted = e.door === "prompt" && e.origin.kind === "plugin";
		if (!isSubmitted && e.door !== "hook-context") return next(e);
		let isChanged = false;
		const content = [];
		for (const block of e.message.content) {
			const written = block.type === "text" ? String(block.text) : "";
			const offer = offerIn(written);
			if (offer === undefined || !written.includes(lineOf(offer))) {
				content.push(block);
				continue;
			}
			const text = chat.insert(offer, await $.session.id()) ?? NOTHING;
			content.push({ ...block, text: written.split(lineOf(offer)).join(text) });
			isChanged = true;
		}
		return next(isChanged ? { ...e, message: { ...e.message, content } } : e);
	});

	on("turn.start", async ($, e, next) => {
		if (chat === undefined || e.agentId !== undefined) return next(e);
		door = "";
		const offer = offerIn(e.text);
		ours = offer !== undefined && e.text.includes(lineOf(offer)) ? { turnId: e.turnId, offer } : undefined;
		if (ours === undefined) {
			chat.turnBegan();
		} else if (!chat.isWanted(ours.offer, await $.session.id())) {
			// It may have ended by itself.
			await $.turn.abort({ turnId: e.turnId }).catch(() => {});
		}
		return next(e);
	});

	on("turn.step", async function* ($, e, next) {
		if (ours !== undefined && ours.turnId === e.turnId && chat !== undefined) {
			// By now its row is stored, with the text or without.
			if (!chat.isInserted(ours.offer)) {
				const { turnId, index } = e;
				return { turnId, index, answer: "", toolUses: [], stopReason: null, usage: null };
			}
			chat.turnBegan();
			ours = undefined;
		}
		return yield* next(e);
	});

	on("turn.complete", async ($, e, next) => {
		if (chat === undefined || e.agentId !== undefined) return next(e);
		// One of ours that had nothing for the model changes nothing.
		const isEmpty = ours !== undefined && ours.turnId === e.turnId && !chat.isInserted(ours.offer);
		for (const offer of chat.inserted()) chat.settle(offer, "arrived");
		if (!isEmpty) {
			const [id, usage] = await Promise.all([$.session.id(), $.session.usage()]);
			chat.turnEnded(id, e.reason === "answer" && door === "response", usage.context.tokens);
		}
		ours = undefined;
		return next(e);
	});
};
