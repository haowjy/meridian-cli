// What Meridian's plugins in Claude and in Pi do alike: they say when a chat could be given something, take what they are
// given, and say what became of it. Everything about the CLI itself is in the plugin that uses this. `chats.rs` is the
// other side.
//
// The person's side comes first. Their prompt never waits longer than PROMPT_LIMIT, and never for a daemon that has
// stopped answering. What is given is submitted as a line without content: the text is only here until the CLI stores
// the row, so that it can be taken back by forgetting it.
//
// Whatever changes how the chat stands names its conversation, and does nothing unless that one is on the screen: what is
// learned late of one that the person has left says nothing of where they are now.

/** With this a prompt is held up for less than 500 ms in all. */
export const PROMPT_LIMIT = 450;
/** How long after a turn, and after the last touch of the box, a turn may be started. */
const AFTER_TURN = 2_000;
const AFTER_TOUCH = 10_000;
const LOOK_AGAIN = 2_000;
const FIRST_RESTART = 1_000;
const LONGEST_RESTART = 60_000;

export type Fate = "arrived" | "not_arrived" | "unknown";

/** One running `chat-bridge`. */
export interface Bridge {
	send(line: string): void;
}

export interface Cli {
	/** Starts a bridge. `heard` gets each line that it prints; `ended` is called once, also when it couldn't start. */
	open(heard: (line: string) => void, ended: () => void): Bridge;
	after(ms: number, run: () => void): void;
	/** Whether nothing runs, no menu is open, and the box is empty. */
	isFree(): boolean | Promise<boolean>;
	/** Submits this line as a turn of its own. False when the CLI didn't take it. */
	submit(line: string, offer: string): boolean | Promise<boolean>;
	/** The conversation on the screen. */
	shown(): string | Promise<string>;
	/**
	 * Looks in that conversation for an offer that this copy never heard of. Another process may have saved it there, also
	 * after this one had loaded the conversation: it is "not_arrived" only by a look that would find that.
	 */
	find(offer: string): Fate | Promise<Fate>;
	/**
	 * Keeps these lines before the person's eyes until it is called again, and none when there are none. They are in no
	 * conversation, the model never reads them, and nothing takes the keyboard.
	 */
	show(lines: Line[]): void;
}

/** Of what the person is shown. The first of what belongs together stands out. */
export interface Line {
	text: string;
	isFirst: boolean;
}

/** What a spawn waits for the person to permit. All of it is text for one line. */
interface AsksPerson {
	spawn: string;
	tool: string;
	detail: string;
	answer: string;
	until_ms: number;
}

/** When it last ended a turn, and in which conversation. */
interface Rest {
	native_id: string;
	since_ms: number;
	context_tokens?: number;
}

/** `word`: the daemon has been told so, by this one. */
type Turn =
	/**
	 * Only a prompt of the person's opens it: there was none since this copy began or the conversation came on the screen,
	 * or the last turn was stopped, failed or was refused something.
	 */
	| { is: "waits"; rest?: Rest; word?: string }
	/** One runs or is about to. */
	| { is: "busy" }
	/** One of ours may start, once nothing else is in its way. */
	| { is: "resting"; rest: Rest; word?: string };

type Offer =
	/** The CLI hasn't got it yet, so it can be taken back. It starts a turn of its own, or goes along with a prompt. */
	| { is: "held"; native_id: string; text: string; startsTurn: boolean }
	/** The CLI has been given it. Whether it saved it nobody knows yet. */
	| { is: "inserted"; native_id: string }
	/** What became of it, said until the daemon has it on disk. */
	| { is: "settling"; fate: Fate }
	| { is: "settled"; fate: Fate };

interface Waiting {
	id: string;
	native_id: string;
	give(offer?: string): void;
}

const LETTERS = "abcdefghijklmnopqrstuvwxyz0123456789";

function randomCharacters(count: number): string {
	const pick = () => LETTERS[Math.floor(Math.random() * LETTERS.length)];
	return Array.from({ length: count }, pick).join("");
}

/** What is submitted in place of the text, for the CLI's hook to find. */
export function lineOf(offer: string): string {
	return `[Meridian] For you: [meridian-offer:${offer}]`;
}

const LINE = /\[Meridian\] For you: \[meridian-offer:([\w.-]+)\]/g;

/**
 * Puts what `give` has for an offer in the place of its line. Anybody can write such a line: only where a text came from
 * says whether it is one of ours.
 */
export function fill(text: string, give: (offer: string) => string | undefined): string {
	return text.replace(LINE, (line: string, offer: string) => give(offer) ?? line);
}

/** What a turn is told that has nothing in it any more. */
export const NOTHING = "[Meridian] Nothing for this conversation.";

/** The last line of what was given: with this in the conversation it has arrived. */
export function proofOf(offer: string): string {
	return `[meridian:${offer}]`;
}

/** The chat's own shell is its agent's, which may not answer. */
function linesOf(open: AsksPerson[], others: number): Line[] {
	const lines = open.flatMap(({ spawn, tool, detail, answer, until_ms }) => {
		const until = new Date(until_ms).toLocaleTimeString();
		return [
			{ text: `[Meridian] ${spawn} asks you to let it use ${tool} ${detail}`, isFirst: true },
			{ text: `Until ${until}, in another terminal: ${answer}`, isFirst: false },
		];
	});
	if (others > 0) lines.push({ text: `[Meridian] More that wait for you after these: ${others}`, isFirst: true });
	return lines;
}

export class Chat {
	private readonly cli: Cli;
	private readonly copy = randomCharacters(12);
	private words = 0;
	private bridge: Bridge | undefined;
	/** A prompt waits for an answer only while the other side gives them. */
	private isAnswering = false;
	private isOver = false;
	private restart = FIRST_RESTART;

	private turn: Turn = { is: "waits" };
	/** The conversation that `turn` is about. Undefined after a switch, until the CLI says it or the person writes there. */
	private here: string | undefined;
	private touched_ms = 0;
	private isLooking = false;
	/** Counts the switches and the lost connections. After each the daemon asks anew what it still wants to know. */
	private changes = 0;
	private waiting: Waiting | undefined;
	private readonly offers = new Map<string, Offer>();
	/** What the daemon last said that the person is asked to permit, and in which conversation. An older one doesn't say. */
	private asks: { native_id?: string; lines: Line[] } | undefined;
	private isShowing = false;

	constructor(cli: Cli, native_id: string) {
		this.cli = cli;
		this.here = native_id;
	}

	/** Not before the daemon has been told which conversation is on the screen: it asks about that one's offers. */
	start(): void {
		if (this.isOver) return;
		let isThis = true;
		const ended = () => {
			if (!isThis) return;
			isThis = false;
			this.disconnected();
			this.bridge = undefined;
			if (this.isOver) return;
			this.cli.after(this.restart, () => this.start());
			this.restart = Math.min(this.restart * 2, LONGEST_RESTART);
		};
		const heard = (line: string) => {
			if (isThis && !this.isOver) this.hear(line);
		};
		const bridge = this.cli.open(heard, ended);
		if (isThis) this.bridge = bridge;
	}

	/** For good: this copy of the plugin is unloaded. */
	stop(): void {
		this.takeAllBack();
		this.isOver = true;
		this.disconnected();
	}

	/** A turn has begun that isn't one of ours being ended. Whatever began it, that doesn't bring the person back. */
	turnBegan(native_id: string): void {
		if (this.here === native_id && this.turn.is !== "waits") this.turn = { is: "busy" };
	}

	/** A turn has a prompt of the person's: it begins with it, or takes it in while it runs. */
	wrote(native_id: string): void {
		this.here ??= native_id;
		if (this.here === native_id && this.turn.is === "waits") this.turn = { is: "busy" };
	}

	/** Not for a turn of ours that was ended before it did anything. */
	turnEnded(native_id: string, isByItself: boolean, context_tokens?: number): void {
		// The CLI may have its line in a queue already. What goes along with a prompt is the person's to send. A stop counts for what
		// hasn't begun wherever it was, as the CLI may not have said yet that the person is in another conversation.
		if (!isByItself) this.takeBack((it) => it.startsTurn);
		if (this.here !== native_id) return;
		const rest = { native_id, since_ms: Date.now(), context_tokens };
		this.turn = { is: isByItself && this.turn.is !== "waits" ? "resting" : "waits", rest };
		this.sayRests();
		this.lookSoon(AFTER_TURN);
	}

	/** The person's prompt was refused, and no turn runs whose end would say so. */
	waits(native_id: string): void {
		if (this.here !== native_id) return;
		this.takeAllBack();
		// Said again, as the daemon may have been told of a prompt since.
		this.turn = { is: "waits", rest: this.turn.is === "busy" ? undefined : this.turn.rest };
		this.lookSoon(LOOK_AGAIN);
	}

	/** The person did something to the box. */
	touched(): void {
		this.touched_ms = Date.now();
	}

	/** The conversation on the screen is another one now, or is about to be: this one, where the CLI knows it already. */
	switched(native_id?: string): void {
		this.here = native_id;
		this.changes += 1;
		this.takeAllBack();
		this.turn = { is: "waits" };
		this.waiting?.give();
		this.show([]);
		if (this.asks !== undefined) {
			const asks = { ...this.asks };
			this.asks = asks;
			// The one that is left may still be on the screen.
			this.cli.after(LOOK_AGAIN, () => void this.showAsks(asks));
		}
		this.lookSoon(LOOK_AGAIN);
	}

	/**
	 * The person's prompt is going out. Resolves to the offer that goes along with it, whose line it then has to carry,
	 * and in time in any case. The prompt may wait for this and for nothing else of ours.
	 */
	prompt(native_id: string): Promise<string | undefined> {
		// That the switch was to this one is no other switch: what is looked for here still is.
		this.here ??= native_id;
		if (this.here !== native_id) this.switched(native_id);
		this.takeAllBack();
		this.turnBegan(native_id);
		this.waiting?.give();
		if (!this.isAnswering) return Promise.resolve(undefined);
		const id = this.word();
		return new Promise((resolve) => {
			const waiting: Waiting = {
				id,
				native_id,
				give: (offer) => {
					if (this.waiting === waiting) this.waiting = undefined;
					resolve(offer);
				},
			};
			this.waiting = waiting;
			this.cli.after(PROMPT_LIMIT, () => {
				if (this.waiting !== waiting) return;
				this.isAnswering = false;
				waiting.give();
			});
			this.say({ say: "prompt", id, native_id });
		});
	}

	/** The CLI is about to store the line of this offer. Undefined when there is nothing to put in its place. */
	insert(id: string, native_id: string): string | undefined {
		const offer = this.offers.get(id);
		if (offer?.is !== "held" || offer.native_id !== native_id) return undefined;
		this.offers.set(id, { is: "inserted", native_id });
		return offer.text;
	}

	/** Whether this copy has ever had to do with it. */
	knows(id: string): boolean {
		return this.offers.has(id);
	}

	/** Those that the CLI has been given, and of which nobody knows yet whether it saved them. */
	inserted(): string[] {
		return [...this.offers].filter(([, it]) => it.is === "inserted").map(([id]) => id);
	}

	settle(id: string, fate: Fate): void {
		const offer = this.offers.get(id);
		if (offer?.is === "settling" || offer?.is === "settled") return;
		this.offers.set(id, { is: "settling", fate });
		this.say({ say: fate, offer: id });
		// Whatever comes next may start now.
		this.lookSoon(LOOK_AGAIN);
	}

	private takeBack(isIt: (offer: Offer & { is: "held" }) => boolean): void {
		for (const [id, offer] of this.offers) {
			if (offer.is === "held" && isIt(offer)) this.settle(id, "not_arrived");
		}
	}

	private takeAllBack(): void {
		this.takeBack(() => true);
	}

	/** What was said of it counts no more. */
	private unsay(): void {
		if (this.turn.is !== "busy") this.turn = { ...this.turn, word: undefined };
	}

	/** Only on the screen of the conversation that it is for. The daemon may hear of a switch before or after the CLI makes it. */
	private async showAsks(asks: NonNullable<Chat["asks"]>): Promise<void> {
		if (this.asks !== asks) return;
		const { native_id, lines } = asks;
		const fits = native_id === undefined || lines.length === 0 || (await this.isShown(native_id));
		if (this.asks !== asks) return;
		this.show(fits ? lines : []);
		if (!fits) this.cli.after(LOOK_AGAIN, () => void this.showAsks(asks));
	}

	private show(lines: Line[]): void {
		if (this.isShowing || lines.length > 0) this.cli.show(lines);
		this.isShowing = lines.length > 0;
	}

	private disconnected(): void {
		// The daemon says again what still counts, as soon as it is there.
		this.asks = undefined;
		this.show([]);
		this.changes += 1;
		this.isAnswering = false;
		this.unsay();
		this.waiting?.give();
	}

	private say(word: object): void {
		if (!this.isOver) this.bridge?.send(`${JSON.stringify(word)}\n`);
	}

	private word(): string {
		this.words += 1;
		return `${this.copy}.${this.words}`;
	}

	private hear(line: string): void {
		let heard;
		try {
			heard = JSON.parse(line);
		} catch {
			return;
		}
		if (!this.isAnswering) {
			this.isAnswering = true;
			this.lookSoon(LOOK_AGAIN);
		}
		if (heard?.bridge === "connected") return this.connected();
		switch (heard?.answer) {
			case "offer":
				return this.take(String(heard.to), String(heard.offer), String(heard.text));
			case "nothing":
				if (heard.to === this.waiting?.id) return this.waiting?.give();
				// The daemon hasn't heard yet that this conversation is on the screen.
				if (this.turn.is !== "busy" && heard.to === this.turn.word) {
					this.unsay();
					this.lookSoon(LOOK_AGAIN);
				}
				return;
			case "ask":
				for (const offer of heard.offers) void this.look(String(offer), String(heard.native_id));
				return;
			case "settled": {
				const offer = this.offers.get(heard.offer);
				if (offer?.is === "settling") this.offers.set(heard.offer, { is: "settled", fate: offer.fate });
				return;
			}
			case "permissions":
				this.asks = { native_id: heard.native_id, lines: linesOf(heard.open, Number(heard.others)) };
				void this.showAsks(this.asks);
				return;
			case "refused":
				this.stop();
		}
	}

	private connected(): void {
		this.restart = FIRST_RESTART;
		this.show([]);
		this.unsay();
		for (const [offer, it] of this.offers) {
			if (it.is === "settling") this.say({ say: it.fate, offer });
		}
		this.sayRests();
		this.lookSoon(LOOK_AGAIN);
	}

	private take(to: string, id: string, text: string): void {
		const { waiting, turn } = this;
		if (waiting?.id === to) {
			this.offers.set(id, { is: "held", native_id: waiting.native_id, text, startsTurn: false });
			waiting.give(id);
		} else if (turn.is === "resting" && turn.word === to) {
			this.unsay();
			this.offers.set(id, { is: "held", native_id: turn.rest.native_id, text, startsTurn: true });
			void this.begin(id);
		} else {
			// The prompt that it was for has gone out alone.
			this.settle(id, "not_arrived");
		}
	}

	private async begin(id: string): Promise<void> {
		const { turn } = this;
		const isWanted = () => this.offers.get(id)?.is === "held";
		let isAsked = false;
		let isTaken = false;
		try {
			// Whoever asks synchronously gets both in one go, with nothing in between.
			const free = this.isRested() && this.cli.isFree();
			if ((typeof free === "boolean" ? free : (await free) && this.isRested()) && isWanted()) {
				isAsked = true;
				const taken = this.cli.submit(lineOf(id), id);
				isTaken = typeof taken === "boolean" ? taken : await taken;
			}
		} catch {
			// Then nothing of it has reached the conversation.
		}
		// It would refuse the next one as well. The person's prompt takes it along.
		if (isAsked && !isTaken && this.turn === turn && turn.is === "resting") this.turn = { is: "waits", rest: turn.rest };
		if (isTaken) return;
		if (isWanted()) this.settle(id, "not_arrived");
		this.sayRests();
	}

	/** Says what became of an offer to this conversation. Of one that this copy has had, it says by itself what it learns. */
	private async look(id: string, native_id: string): Promise<void> {
		const known = this.offers.get(id);
		if (known !== undefined) {
			if ("fate" in known) this.say({ say: known.fate, offer: id });
			return;
		}
		const { changes } = this;
		if (!(await this.isShown(native_id))) {
			// The daemon may hear of a switch before the CLI has made it.
			this.cli.after(LOOK_AGAIN, () => {
				if (this.changes === changes) void this.look(id, native_id);
			});
			return;
		}
		let fate: Fate = "unknown";
		try {
			fate = await this.cli.find(id);
		} catch {
			// It can't be looked for.
		}
		if ((await this.isShown(native_id)) && this.changes === changes) this.settle(id, fate);
	}

	private async isShown(native_id: string): Promise<boolean> {
		try {
			return (await this.cli.shown()) === native_id;
		} catch {
			return false;
		}
	}

	private isRested(): boolean {
		const now = Date.now();
		const { turn } = this;
		return turn.is === "resting" && now - turn.rest.since_ms >= AFTER_TURN && now - this.touched_ms >= AFTER_TOUCH;
	}

	/** It may be long until it is ready: a draft may stay in the box. */
	private sayRests(): void {
		if (this.turn.is === "resting") this.say({ say: "rests", ...this.turn.rest });
	}

	private lookSoon(ms: number): void {
		if (this.isLooking || this.isOver) return;
		this.isLooking = true;
		this.cli.after(ms, () => {
			this.isLooking = false;
			void this.sayHow();
		});
	}

	/** Tells the daemon what may open this conversation, once for each time that this changes. */
	private async sayHow(): Promise<void> {
		const { turn } = this;
		// Once it is connected, or a turn has ended, somebody looks again.
		if (turn.is === "busy" || turn.word !== undefined || !this.isAnswering || this.isOver) return;
		if (turn.is === "waits") return this.sayWaits(turn);
		let isFree = false;
		try {
			isFree = this.isRested() && (await this.cli.isFree());
		} catch {
			// The CLI can't say it just now.
		}
		if (this.turn !== turn) return;
		if (!isFree) return this.lookSoon(LOOK_AGAIN);
		// Nothing is queued any more, so the prompt that it went along with was pulled back.
		this.takeAllBack();
		const isOpen = (it: Offer) => it.is === "inserted" && it.native_id === turn.rest.native_id;
		if ([...this.offers.values()].some(isOpen)) return this.lookSoon(LOOK_AGAIN);
		const word = this.word();
		this.turn = { ...turn, word };
		this.say({ say: "ready", id: word, ...turn.rest });
	}

	private async sayWaits(turn: Turn & { is: "waits" }): Promise<void> {
		let shown = "";
		try {
			shown = await this.cli.shown();
		} catch {
			// The CLI can't say it just now.
		}
		if (this.turn !== turn) return;
		if (shown === "") return this.lookSoon(LOOK_AGAIN);
		const word = this.word();
		const rest = this.here === shown ? turn.rest : undefined;
		this.here = shown;
		this.turn = { ...turn, rest, word };
		this.say({ say: "waits", id: word, native_id: shown, ...rest });
	}
}
