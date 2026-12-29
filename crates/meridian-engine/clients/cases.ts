// Plays what happens to a chat against `chat.ts`, and makes up more of it. `shim/chat.rs` in `meridian` has to say and do the
// same (`cargo xtask check-clients`).

import { mock } from "node:test";
import { type Bridge, Chat, type Cli, type Fate } from "./chat.ts";

export type Step = [string, ...any[]];
export interface Case {
	name: string;
	do: Step[];
	is: any[][];
}

const START = 1_000_000_000;
/** The first restart of a bridge in `chat.ts`. Whoever plays connects it again. */
const RESTART = 1_000;

export async function play(steps: Step[]): Promise<any[][]> {
	mock.timers.enable({ apis: ["setTimeout", "Date"], now: START });
	try {
		return await playNow(steps);
	} finally {
		mock.timers.reset();
	}
}

async function playNow(steps: Step[]): Promise<any[][]> {
	const seen: any[][] = [];
	const ids: string[] = [];
	let shown = "A";
	let hear = (_: string) => {};
	let lose = () => {};
	const note = (...what: any[]) => void seen.push([Date.now() - START, ...what.filter((it) => it !== undefined)]);
	const wordOf = (id: string) => ids.indexOf(id) + 1;
	const cli: Cli = {
		open(heard, ended): Bridge {
			hear = heard;
			lose = ended;
			return {
				send(line) {
					const { say, id, native_id, since_ms, context_tokens, offer } = JSON.parse(line);
					if (id !== undefined) ids.push(id);
					const since = since_ms === undefined ? undefined : since_ms - START;
					note(say, offer, id && wordOf(id), native_id, since, context_tokens);
				},
			};
		},
		after(ms, run) {
			if (ms !== RESTART) setTimeout(run, ms);
		},
		isFree: () => true,
		submit(_, offer) {
			chat.insert(offer, shown);
			note("starts", offer);
			return true;
		},
		shown: () => shown,
		show(lines) {
			if (lines[0]) note("shows", lines[0].text.split(" ")[1]);
		},
		find: (offer) => (offer === "there" ? "arrived" : "unknown") as Fate,
	};
	const chat = new Chat(cli, shown);
	const tell = (answer: object) => hear(JSON.stringify(answer));
	const rest = async () => {
		for (let i = 0; i < 8; i++) await Promise.resolve();
	};
	for (const [what, ...more] of steps) {
		switch (what) {
			case "pass":
				for (let left = more[0]; left > 0; left -= 50) {
					mock.timers.tick(Math.min(left, 50));
					await rest();
				}
				break;
			case "connected":
				chat.start();
				tell({ bridge: "connected" });
				break;
			case "disconnected":
				lose();
				break;
			case "turn_began":
				chat.turnBegan(more[0] ?? shown);
				break;
			case "wrote":
				chat.wrote(more[0] ?? shown);
				break;
			case "waits":
				chat.waits(more[0] ?? shown);
				break;
			case "turn_ended":
				chat.turnEnded(more[2] ?? shown, more[0], more[1]);
				break;
			case "switched":
				shown = more[0];
				chat.switched(shown);
				break;
			case "prompt": {
				const at = shown;
				void chat.prompt(at).then((offer) => {
					if (offer !== undefined) chat.insert(offer, at);
					note("goes", offer);
				});
				break;
			}
			case "offer": {
				const to = ids[ids.length - (more[0] === "last" ? 1 : 2)] ?? "none";
				tell({ answer: "offer", to, offer: more[1], text: "a report" });
				break;
			}
			case "nothing":
				tell({ answer: "nothing", to: ids.at(-1) ?? "none" });
				break;
			case "ask":
				tell({ answer: "ask", native_id: shown, offers: [more[0]] });
				break;
			case "settled":
				tell({ answer: "settled", offer: more[0] });
				break;
			case "settle":
				chat.settle(more[0], more[1]);
				break;
			case "permissions": {
				const ask = { spawn: more[1], tool: "", detail: "", answer: "", until_ms: START };
				tell({ answer: "permissions", native_id: more[0], open: [ask], others: 0 });
				break;
			}
			case "refused":
				tell({ answer: "refused", message: "" });
				break;
			default:
				throw new Error(what);
		}
		await rest();
	}
	const all = [...seen];
	chat.stop();
	return all;
}

/** A chain of events that can follow each other, always the same for a number. */
export function madeUp(number: number): Step[] {
	let state = number * 2654435761 + 1;
	const below = (count: number) => {
		state = (Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9) | 0;
		return ((state >>> 8) & 0xffff) % count;
	};
	const steps: Step[] = [["connected"]];
	const offers: string[] = [];
	let isConnected = true;
	let isRunning = false;
	let shown = "A";
	while (steps.length < 40) {
		const offer = offers[below(offers.length || 1)];
		const other = shown === "A" ? "B" : "A";
		switch (below(15)) {
			case 0:
			case 1:
				steps.push(["pass", [100, 450, 1000, 2000, 2500, 5000][below(6)]!]);
				break;
			case 2:
				steps.push([isConnected ? "disconnected" : "connected"]);
				isConnected = !isConnected;
				break;
			case 3:
				if (!isRunning) steps.push(["turn_began"]);
				isRunning = true;
				break;
			case 4:
				steps.push(["prompt"]);
				if (below(3) > 0) {
					if (isConnected) steps.push(below(2) ? ["nothing"] : ["pass", 450]);
					steps.push(["wrote"]);
					isRunning = true;
				} else if (!isRunning) {
					steps.push(["waits"]);
				}
				break;
			case 5:
			case 6:
			case 7:
				if (isRunning) steps.push(["turn_ended", below(4) > 0, 10 * below(5)], ["pass", 2000 + 500 * below(5)]);
				isRunning = false;
				break;
			case 8:
				shown = other;
				steps.push(["switched", shown]);
				isRunning = false;
				break;
			case 9:
			case 10:
				if (!isConnected) break;
				offers.push(`o${offers.length + 1}`);
				steps.push(["offer", below(4) ? "last" : "before", offers.at(-1)]);
				break;
			case 11:
				if (isConnected) steps.push(["nothing"]);
				break;
			case 12:
				if (offer) steps.push(["settle", offer, ["arrived", "not_arrived", "unknown"][below(3)]]);
				break;
			case 13:
				if (isConnected) steps.push(offer && below(2) ? ["settled", offer] : ["ask", offer && below(2) ? offer : below(2) ? "there" : "gone"]);
				break;
			case 14:
				// Of the conversation that isn't on the screen.
				steps.push([["waits", other], ["wrote", other], ["turn_began", other], ["turn_ended", below(2) > 0, 5, other]][below(4)] as Step);
		}
	}
	return steps;
}

// With a count it prints as many, each with what became of it.
const count = Number(process.argv[2] ?? 0);
if (count > 0) {
	const cases: Case[] = [];
	for (let number = 1; number <= count; number++) {
		const steps = madeUp(number);
		cases.push({ name: `made up ${number}`, do: steps, is: await play(steps) });
	}
	process.stdout.write(JSON.stringify({ cases }));
}
