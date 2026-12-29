// `chat.ts` in a stand-in for a CLI that does no more than both real ones do: it queues what is submitted, begins it in
// whichever conversation is then on the screen, and saves its rows. `cargo xtask check-clients` runs this.

import assert from "node:assert/strict";
import { mock, test } from "node:test";
import cases from "./cases.json" with { type: "json" };
import { type Case, play } from "./cases.ts";
import { type Bridge, Chat, type Cli, type Fate, type Line, NOTHING, PROMPT_LIMIT, fill, lineOf, proofOf } from "./chat.ts";

interface Row {
	conversation: string;
	text: string;
}

/** The plugin's side of a CLI, with the daemon as a script plays it. */
class Stand implements Cli {
	conversation = "A";
	rows: Row[] = [];
	queue: { offer: string; from: "ready" | "prompt" }[] = [];
	said: Record<string, any>[] = [];
	box = "";
	isRunning = false;
	canSubmit = true;
	bridges = 0;
	/** What the person has before their eyes. */
	screen: Line[] = [];
	hear: (line: string) => void = () => {};
	lose: () => void = () => {};
	chat = new Chat(this, this.conversation);

	open(heard: (line: string) => void, ended: () => void): Bridge {
		this.bridges += 1;
		this.hear = heard;
		this.lose = ended;
		return { send: (line) => void this.said.push(JSON.parse(line)) };
	}
	after(ms: number, run: () => void): void {
		setTimeout(run, ms);
	}
	isFree(): boolean {
		return !this.isRunning && this.box === "";
	}
	submit(_: string, offer: string): boolean {
		if (this.canSubmit) this.queue.push({ offer, from: "ready" });
		return this.canSubmit;
	}
	shown(): string {
		return this.conversation;
	}
	find(offer: string): Fate {
		const isThere = (it: Row) => it.conversation === this.conversation && it.text.includes(proofOf(offer));
		return this.rows.some(isThere) ? "arrived" : "unknown";
	}

	show(lines: Line[]): void {
		this.screen = lines;
	}

	tell(answer: object): void {
		this.hear(JSON.stringify(answer));
	}
	connect(): void {
		this.tell({ bridge: "connected" });
	}
	last(say: string): Record<string, any> | undefined {
		return this.said.filter((it) => it.say === say).at(-1);
	}
	offer(to: string, offer: string): void {
		this.tell({ answer: "offer", to, offer, text: `the report ${proofOf(offer)}` });
	}
	/** What is next in the queue begins, as each plugin's hooks have it. */
	begin(): void {
		const next = this.queue.shift();
		if (next === undefined) return;
		const text = fill(lineOf(next.offer), (it) => this.chat.insert(it, this.conversation) ?? NOTHING);
		this.rows.push({ conversation: this.conversation, text });
		if (text !== NOTHING) {
			this.chat.turnBegan(this.conversation);
			this.isRunning = true;
		}
	}
	end(isByItself = true): void {
		if (!this.isRunning) return;
		this.isRunning = false;
		for (const id of this.chat.inserted()) this.chat.settle(id, "arrived");
		this.chat.turnEnded(this.conversation, isByItself, 1000);
	}
	reload(): void {
		// The old copy is gone, and nobody hears it any more.
		this.lose();
		this.chat.stop();
		this.chat = new Chat(this, this.conversation);
		this.chat.start();
		this.connect();
	}
}

async function pass(ms: number): Promise<void> {
	for (let left = ms; left > 0; left -= 500) {
		mock.timers.tick(Math.min(left, 500));
		for (let i = 0; i < 6; i++) await Promise.resolve();
	}
}

async function ready(): Promise<Stand> {
	const stand = new Stand();
	stand.chat.start();
	stand.connect();
	stand.chat.wrote(stand.conversation);
	stand.chat.turnEnded("A", true, 1000);
	await pass(20_000);
	return stand;
}

function withClock(name: string, run: () => Promise<void>): void {
	test(name, async () => {
		mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000_000 });
		try {
			await run();
		} finally {
			mock.timers.reset();
		}
	});
}

withClock("says that it is ready again to a daemon that is new behind the same bridge", async () => {
	const stand = await ready();
	const before = stand.last("ready")!.id;
	stand.connect();
	await pass(5_000);
	assert.notEqual(stand.last("ready")!.id, before);
	assert.equal(stand.bridges, 1);
});

withClock("it waits for its person until a turn of theirs has ended by itself, and says so once", async () => {
	const stand = new Stand();
	const words = () => stand.said.map(({ id: _, ...it }) => it);
	stand.box = "a draft";
	stand.chat.start();
	stand.connect();
	await pass(60_000);
	assert.deepEqual(words(), [{ say: "waits", native_id: "A" }]);
	stand.box = "";
	stand.chat.wrote(stand.conversation);
	stand.chat.turnEnded("A", false, 55);
	await pass(60_000);
	const { since_ms, ...stopped } = words()[1];
	assert.ok(since_ms > 1_000_000_000);
	assert.deepEqual(stopped, { say: "waits", native_id: "A", context_tokens: 55 });
	stand.conversation = "B";
	stand.chat.switched();
	await pass(60_000);
	assert.deepEqual(words().slice(2), [{ say: "waits", native_id: "B" }]);
	stand.conversation = "A";
	stand.chat.switched();
	stand.chat.wrote(stand.conversation);
	stand.chat.turnEnded("A", true, 77);
	await pass(1_500);
	assert.deepEqual(words().slice(3), [{ say: "rests", native_id: "A", since_ms: Date.now() - 1_500, context_tokens: 77 }]);
	await pass(1_500);
	const { id, ...rest } = stand.last("ready")!;
	assert.deepEqual(rest, { say: "ready", native_id: "A", since_ms: rest.since_ms, context_tokens: 77 });
	void stand.chat.prompt("A");
	await pass(60_000);
	assert.equal(stand.said.length, 6);
});

withClock("after a turn was stopped, one that something else began doesn't make it ready", async () => {
	const stand = await ready();
	const before = stand.last("ready")!.id;
	const turn = async (isPersons: boolean, isByItself: boolean) => {
		stand.chat.turnBegan(stand.conversation);
		if (isPersons) stand.chat.wrote(stand.conversation);
		stand.chat.turnEnded("A", isByItself, 1000);
		await pass(20_000);
	};
	await turn(true, false);
	await turn(false, true);
	await turn(false, true);
	assert.equal(stand.last("ready")!.id, before);
	await turn(true, true);
	const after = stand.last("ready")!.id;
	assert.notEqual(after, before);
	await turn(false, true);
	assert.notEqual(stand.last("ready")!.id, after);
});

withClock("a ready that gets nothing is said again after a while", async () => {
	const stand = await ready();
	const { id, ...rest } = stand.last("ready")!;
	stand.tell({ answer: "nothing", to: id });
	assert.equal(stand.last("ready")!.id, id);
	await pass(3_000);
	const { id: next, ...same } = stand.last("ready")!;
	assert.notEqual(next, id);
	assert.deepEqual(same, rest);
	// What comes for the first one is too late.
	stand.offer(id, "c1.a");
	assert.deepEqual(stand.queue, []);
});

withClock("when a turn is stopped, what starts one by itself is taken back, and what goes along isn't", async () => {
	const stand = await ready();
	stand.offer(stand.last("ready")!.id, "c1.a");
	assert.equal(stand.queue.length, 1);
	// Something else has begun a turn before it.
	stand.chat.turnBegan(stand.conversation);
	stand.isRunning = true;
	stand.end(false);
	assert.equal(stand.last("not_arrived")!.offer, "c1.a");
	stand.begin();
	assert.deepEqual([stand.isRunning, stand.rows.at(-1)!.text], [false, NOTHING]);
	const along = stand.chat.prompt("A");
	stand.offer(stand.last("prompt")!.id, "c1.b");
	assert.equal(await along, "c1.b");
	stand.isRunning = true;
	stand.end(false);
	assert.equal(stand.last("not_arrived")!.offer, "c1.a");
	assert.equal(stand.chat.insert("c1.b", "A"), `the report ${proofOf("c1.b")}`);
});

withClock("an offer is only looked for in the conversation that it was made to", async () => {
	const stand = await ready();
	stand.rows.push({ conversation: "A", text: `the report ${proofOf("c1.a")}` });
	const ask = async (native_id: string) => {
		stand.tell({ answer: "ask", native_id, offers: ["c1.a"] });
		await pass(500);
	};
	const fates = () => stand.said.filter((it) => "offer" in it).length;
	const said = fates();
	stand.conversation = "B";
	await ask("A");
	stand.chat.switched();
	stand.conversation = "A";
	await pass(5_000);
	assert.equal(fates(), said);
	const find = stand.find.bind(stand);
	// The person goes on to another one while it looks.
	stand.find = (offer) => {
		const fate = find(offer);
		stand.chat.switched();
		stand.conversation = "B";
		return fate;
	};
	await ask("A");
	assert.equal(fates(), said);
	stand.find = find;
	// The daemon has heard that they are back before the CLI has made the switch.
	stand.chat.switched();
	await ask("A");
	assert.equal(fates(), said);
	stand.conversation = "A";
	await pass(2_500);
	assert.deepEqual(stand.said.at(-1), { say: "arrived", offer: "c1.a" });
	// And their prompt is the first to name the conversation. That is no other switch, and nobody would ask again.
	stand.conversation = "B";
	stand.chat.switched();
	stand.rows.push({ conversation: "A", text: `the report ${proofOf("c1.b")}` });
	stand.tell({ answer: "ask", native_id: "A", offers: ["c1.b"], yours: false });
	await pass(500);
	stand.conversation = "A";
	void stand.chat.prompt("A");
	await pass(2_500);
	assert.deepEqual(stand.last("arrived"), { say: "arrived", offer: "c1.b" });
});

withClock("a line of ours is replaced only for who knows the offer in it", async () => {
	const text = `${lineOf("c1.a")} and ${lineOf("c1.b")}`;
	assert.equal(fill(text, (it) => (it === "c1.b" ? "$& the report" : undefined)), `${lineOf("c1.a")} and $& the report`);
});

withClock("a draft keeps it from being ready, and takes back an offer", async () => {
	const stand = await ready();
	const first = stand.last("ready")!.id;
	stand.box = "a draft";
	stand.chat.touched();
	stand.offer(first, "c1.a");
	await pass(60_000);
	assert.deepEqual(stand.queue, []);
	assert.equal(stand.last("not_arrived")!.offer, "c1.a");
	assert.equal(stand.last("ready")!.id, first);
	stand.box = "";
	stand.chat.touched();
	await pass(9_500);
	assert.equal(stand.last("ready")!.id, first);
	await pass(3_000);
	assert.notEqual(stand.last("ready")!.id, first);
});

withClock("a prompt waits its limit once, and not at all for what doesn't answer", async () => {
	const stand = await ready();
	const sent = Date.now();
	const waits = stand.chat.prompt("A");
	const { id } = stand.last("prompt")!;
	await pass(PROMPT_LIMIT);
	assert.equal(await waits, undefined);
	assert.equal(Date.now() - sent, PROMPT_LIMIT);
	const prompts = stand.said.length;
	assert.equal(await stand.chat.prompt("A"), undefined);
	assert.equal(stand.said.length, prompts);
	// It comes too late, but shows that there are answers again.
	stand.offer(id, "c1.a");
	assert.equal(stand.last("not_arrived")!.offer, "c1.a");
	const next = stand.chat.prompt("A");
	stand.offer(stand.last("prompt")!.id, "c1.b");
	assert.equal(await next, "c1.b");
	assert.equal(stand.chat.insert("c1.b", "A"), `the report ${proofOf("c1.b")}`);
	assert.equal(stand.chat.insert("c1.b", "A"), undefined);
});

withClock("what goes along with a prompt that is pulled back is taken back once nothing runs", async () => {
	const stand = await ready();
	stand.isRunning = true;
	const along = stand.chat.prompt("A");
	stand.offer(stand.last("prompt")!.id, "c1.a");
	assert.equal(await along, "c1.a");
	await pass(20_000);
	assert.equal(stand.last("not_arrived"), undefined);
	const first = stand.last("ready");
	stand.end();
	await pass(3_000);
	assert.equal(stand.last("not_arrived")!.offer, "c1.a");
	assert.notEqual(stand.last("ready"), first);
});

withClock("a prompt goes out at once when its bridge ends", async () => {
	const stand = await ready();
	const waits = stand.chat.prompt("A");
	stand.lose();
	assert.equal(await waits, undefined);
	assert.equal(await stand.chat.prompt("A"), undefined);
	await pass(1_000);
	assert.equal(stand.bridges, 2);
});

withClock("what the CLI refuses isn't offered again before the person's next prompt", async () => {
	const stand = await ready();
	stand.canSubmit = false;
	const first = stand.last("ready")!.id;
	stand.offer(first, "c1.a");
	await pass(60_000);
	assert.equal(stand.last("not_arrived")!.offer, "c1.a");
	assert.equal(stand.last("ready")!.id, first);
	stand.chat.wrote(stand.conversation);
	stand.chat.turnEnded("A", true, 1000);
	await pass(20_000);
	assert.notEqual(stand.last("ready")!.id, first);
});

withClock("a fate is said again until it is settled", async () => {
	const stand = await ready();
	stand.canSubmit = false;
	stand.offer(stand.last("ready")!.id, "c1.a");
	await pass(500);
	const count = () => stand.said.filter((it) => it.say === "not_arrived").length;
	assert.equal(count(), 1);
	stand.connect();
	assert.equal(count(), 2);
	stand.tell({ answer: "ask", native_id: "B", offers: ["c1.a"] });
	assert.equal(count(), 3);
	stand.tell({ answer: "settled", offer: "c1.a" });
	stand.connect();
	assert.equal(count(), 3);
});

withClock("the person sees what waits for them as long as it is known to, and nothing else changes by it", async () => {
	const stand = await ready();
	const ask = (spawn: string) => {
		return { spawn, tool: "Write", detail: '{"path":"x"}', answer: `answer ${spawn}`, until_ms: Date.now() + 240_000 };
	};
	const open = [ask("p1"), ask("p2")];
	const tell = (asks: object[], others: number) => stand.tell({ answer: "permissions", open: asks, others });
	const hasAll = (asks: ReturnType<typeof ask>[]) => {
		const text = stand.screen.map((it) => it.text).join("\n");
		return asks.every((it) => [it.spawn, it.tool, it.detail, it.answer].every((part) => text.includes(part)));
	};
	stand.box = "a draft";
	const said = stand.said.length;
	tell(open, 7);
	assert.ok(hasAll(open) && stand.screen.some((it) => it.text.includes("7")));
	tell([open[1]], 0);
	assert.ok(hasAll([open[1]]) && !hasAll([open[0]]));
	tell([], 0);
	assert.deepEqual(stand.screen, []);
	assert.deepEqual([stand.said.length, stand.queue.length, stand.rows.length, stand.box], [said, 0, 0, "a draft"]);
	// Whoever knows whether it still counts is gone, or is another one.
	for (const change of [() => stand.lose(), () => stand.connect(), () => stand.chat.stop()]) {
		tell(open, 0);
		assert.ok(hasAll(open));
		change();
		assert.deepEqual(stand.screen, []);
		await pass(1_000);
	}
});

withClock("a refused plugin starts no bridge and says nothing any more", async () => {
	const stand = await ready();
	stand.tell({ answer: "refused", message: "no" });
	stand.lose();
	const said = stand.said.length;
	assert.equal(await stand.chat.prompt("A"), undefined);
	stand.chat.turnEnded("A", true);
	await pass(120_000);
	assert.deepEqual([stand.bridges, stand.said.length], [1, said]);
});

withClock("a bridge that can't start is tried ever less often", async () => {
	const stand = new Stand();
	stand.open = (_, ended) => {
		stand.bridges += 1;
		ended();
		return { send: () => assert.fail("it isn't there") };
	};
	stand.chat.start();
	await pass(600_000);
	assert.ok(stand.bridges > 8 && stand.bridges < 20, `${stand.bridges}`);
});

/** What can happen around an offer. Each may come when it makes no sense, and then does nothing. */
const MOMENTS: Record<string, (stand: Stand) => void> = {
	prompt: (it) => {
		const { conversation, chat } = it;
		void chat.prompt(conversation).then((offer) => {
			if (offer !== undefined) it.queue.push({ offer, from: "prompt" });
		});
		it.box = "";
	},
	along: (it) => it.offer(it.last("prompt")?.id ?? "", `c1.p${it.said.length}`),
	again: (it) => it.offer(it.last("ready")?.id ?? "", `c1.r${it.said.length}`),
	switch: (it) => {
		it.chat.switched();
		it.conversation = it.conversation === "A" ? "B" : "A";
	},
	// The CLI has said nothing of it yet, or never does.
	slip: (it) => {
		it.conversation = it.conversation === "A" ? "B" : "A";
	},
	reload: (it) => it.reload(),
	begin: (it) => it.begin(),
	end: (it) => it.end(),
	// The person's Esc, an error or a "no", in one of ours or in one that something else began.
	stop: (it) => {
		it.isRunning = true;
		it.end(false);
	},
	nothing: (it) => it.tell({ answer: "nothing", to: it.last("ready")?.id }),
	type: (it) => {
		it.box = "x";
		it.chat.touched();
	},
	lose: (it) => {
		it.lose();
	},
};

/** The daemon, from what it was told and what it offered. */
function check(stand: Stand, offers: Map<string, string>, order: string): void {
	for (const [offer, conversation] of offers) {
		const saved = stand.rows.filter((it) => it.text.includes(proofOf(offer)));
		assert.ok(saved.length <= 1, `${offer} is saved twice: ${order}`);
		assert.ok(saved.every((it) => it.conversation === conversation), `${offer} is in another conversation: ${order}`);
		const fates = new Set(stand.said.filter((it) => it.offer === offer).map((it) => it.say));
		if (fates.has("arrived")) assert.equal(saved.length, 1, `${offer} never arrived: ${order}`);
		if (fates.has("not_arrived")) assert.equal(saved.length, 0, `${offer} did arrive: ${order}`);
	}
}

withClock("whatever comes around an offer, it is only where it belongs, and what is said of it is true", async () => {
	const names = Object.keys(MOMENTS);
	for (let number = 0; number < names.length ** 4; number++) {
		const order = [0, 1, 2, 3].map((it) => names[Math.floor(number / names.length ** it) % names.length]);
		const stand = await ready();
		const offers = new Map([["c1.first", "A"]]);
		const asked = new Map<string, string>();
		const send = stand.offer.bind(stand);
		stand.offer = (to, offer) => {
			const word = stand.said.find((it) => it.id === to);
			if (word === undefined || asked.has(to)) return;
			asked.set(to, offer);
			offers.set(offer, word.native_id);
			send(to, offer);
		};
		stand.offer(stand.last("ready")!.id, "c1.first");
		for (const name of order) {
			const prompts = stand.said.filter((it) => it.say === "prompt").length;
			MOMENTS[name](stand);
			for (let i = 0; i < 6; i++) await Promise.resolve();
			const isSent = stand.said.filter((it) => it.say === "prompt").length > prompts;
			if (isSent || name === "stop") {
				// Nothing begins by itself after that before a turn has ended well.
				const mine = stand.queue.filter((it) => it.from === "ready");
				for (const { offer } of mine) assert.equal(stand.chat.insert(offer, "A"), undefined, `${offer}: ${order}`);
			}
		}
		check(stand, offers, order.join(", "));
		// All that is still queued comes up, and the daemon asks about what it hasn't heard of.
		while (stand.queue.length > 0) stand.begin();
		stand.end();
		await pass(1_000);
		for (const [offer, conversation] of offers) {
			stand.conversation = conversation;
			stand.tell({ answer: "ask", native_id: conversation, offers: [offer] });
			for (let i = 0; i < 6; i++) await Promise.resolve();
		}
		check(stand, offers, order.join(", "));
		stand.chat.stop();
		mock.timers.reset();
		mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000_000 });
	}
});

// `meridian`'s client for a CLI with a server is held to the same.
for (const { name, do: steps, is } of cases.cases as Case[]) {
	test(name, async () => assert.deepEqual(await play(steps), is));
}
