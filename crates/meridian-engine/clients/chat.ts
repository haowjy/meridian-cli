// What Meridian's plugins in Claude and in Pi do alike: they say when a chat could be given something, take what they are
// given, and say what became of it. Everything about the CLI itself is in the plugin that uses this. `chats.rs` is the
// other side.
//
// The person's side comes first. Their prompt never waits longer than PROMPT_LIMIT, and never for a daemon that has
// stopped answering. What is given is submitted as a line without content: the text is only here until the CLI stores
// the row, so that it can be taken back by forgetting it.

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
	/** Looks for an offer in the conversation that this copy never heard of. */
	find(offer: string): Fate | Promise<Fate>;
}

interface Offer {
	/** The conversation that asked for what is in it. */
	native_id: string;
	/** Until the CLI has it, or it is taken back. */
	text?: string;
	fate?: Fate;
}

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
	return `[Meridian] For you: ${markOf(offer)}`;
}

export function markOf(offer: string): string {
	return `[meridian-offer:${offer}]`;
}

/** What a turn is told that has nothing in it any more. */
export const NOTHING = "[Meridian] Nothing for this conversation.";

/** The offer whose line this is. */
export function offerIn(text: string): string | undefined {
	return /\[meridian-offer:([\w.-]+)\]/.exec(text)?.[1];
}

/** The last line of what was given: with this in the conversation it has arrived. */
export function proofOf(offer: string): string {
	return `[meridian:${offer}]`;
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

	/** The last turn, if it ended by itself, the person has come back since one was stopped, and has sent nothing since. */
	private rest: { native_id: string; since_ms: number; context_tokens?: number } | undefined;
	/** A turn was stopped, failed or was refused something, and none has had a prompt of the person's since. */
	private isStopped = false;
	private touched_ms = 0;
	private ready: string | undefined;
	private isLooking = false;
	private waiting: Waiting | undefined;
	private readonly offers = new Map<string, Offer>();

	constructor(cli: Cli) {
		this.cli = cli;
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
		this.forget();
		this.isOver = true;
		this.disconnected();
	}

	/** A turn has begun that isn't one of ours being ended. */
	turnBegan(): void {
		this.rest = undefined;
		this.ready = undefined;
	}

	/** A turn has a prompt of the person's: it begins with it, or takes it in while it runs. */
	wrote(): void {
		this.isStopped = false;
	}

	/**
	 * Not for a turn of ours that was ended before it did anything. For a conversation that is opened, it says so of its
	 * last turn if that was stopped.
	 */
	turnEnded(native_id: string, isByItself: boolean, context_tokens?: number): void {
		this.ready = undefined;
		// Something else may begin a turn after the person has stopped one. That it ends well doesn't bring them back.
		if (!isByItself) this.isStopped = true;
		this.rest = !this.isStopped ? { native_id, since_ms: Date.now(), context_tokens } : undefined;
		this.lookSoon(AFTER_TURN);
	}

	/** The person did something to the box. */
	touched(): void {
		this.touched_ms = Date.now();
	}

	/** The conversation on the screen is another one now, or is about to be. */
	switched(): void {
		this.forget();
		this.turnBegan();
		this.waiting?.give();
	}

	/**
	 * The person's prompt is going out. Resolves to the offer that goes along with it, whose line it then has to carry,
	 * and in time in any case. The prompt may wait for this and for nothing else of ours.
	 */
	prompt(native_id: string): Promise<string | undefined> {
		this.forget();
		this.turnBegan();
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
		if (offer?.text === undefined || offer.native_id !== native_id) return undefined;
		const text = offer.text;
		offer.text = undefined;
		return text;
	}

	/** Whether the turn that begins with this is to go on. */
	isWanted(id: string, native_id: string): boolean {
		return this.offers.get(id)?.native_id === native_id && this.offers.get(id)?.fate === undefined;
	}

	isInserted(id: string): boolean {
		return this.inserted().includes(id);
	}

	/** Those that the CLI has been given, and of which nobody knows yet whether it saved them. */
	inserted(): string[] {
		const open = [...this.offers].filter(([, it]) => it.fate === undefined && it.text === undefined);
		return open.map(([id]) => id);
	}

	/** Says so until the daemon has it on disk. */
	settle(id: string, fate: Fate): void {
		const offer = this.offers.get(id) ?? { native_id: "" };
		if (offer.fate !== undefined) return;
		offer.text = undefined;
		offer.fate = fate;
		this.offers.set(id, offer);
		this.say({ say: fate, offer: id });
		// Whatever comes next may start now.
		this.lookSoon(LOOK_AGAIN);
	}

	/** Takes back what the CLI hasn't been given yet. */
	forget(): void {
		for (const [id, offer] of this.offers) {
			if (offer.text !== undefined) this.settle(id, "not_arrived");
		}
	}

	private disconnected(): void {
		this.isAnswering = false;
		this.ready = undefined;
		this.waiting?.give();
	}

	private say(word: object): void {
		this.bridge?.send(`${JSON.stringify(word)}\n`);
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
				if (heard.to === this.waiting?.id) this.waiting?.give();
				return;
			case "ask":
				for (const offer of heard.offers) void this.look(String(offer));
				return;
			case "settled":
				if (this.offers.get(heard.offer)?.fate !== undefined) this.offers.delete(heard.offer);
				return;
			case "refused":
				this.stop();
		}
	}

	private connected(): void {
		this.restart = FIRST_RESTART;
		this.ready = undefined;
		for (const [offer, { fate }] of this.offers) {
			if (fate !== undefined) this.say({ say: fate, offer });
		}
		this.lookSoon(LOOK_AGAIN);
	}

	private take(to: string, id: string, text: string): void {
		const { waiting, rest } = this;
		if (waiting?.id === to) {
			this.offers.set(id, { native_id: waiting.native_id, text });
			waiting.give(id);
		} else if (rest !== undefined && this.ready === to) {
			this.ready = undefined;
			this.offers.set(id, { native_id: rest.native_id, text });
			void this.begin(id);
		} else {
			// The prompt that it was for has gone out alone.
			this.settle(id, "not_arrived");
		}
	}

	private async begin(id: string): Promise<void> {
		const { rest } = this;
		const isWanted = () => this.offers.get(id)?.text !== undefined;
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
		// It would refuse the next one as well. The person's prompt takes it along, or the next turn's end is another chance.
		if (isAsked && !isTaken && this.rest === rest) this.rest = undefined;
		if (!isTaken && isWanted()) this.settle(id, "not_arrived");
	}

	/** Of one that this copy has had, it says by itself what it learns. */
	private async look(id: string): Promise<void> {
		const known = this.offers.get(id);
		if (known !== undefined) {
			if (known.fate !== undefined) this.say({ say: known.fate, offer: id });
			return;
		}
		let fate: Fate = "unknown";
		try {
			fate = await this.cli.find(id);
		} catch {
			// It can't be looked for.
		}
		this.settle(id, fate);
	}

	private isRested(): boolean {
		const now = Date.now();
		const { rest } = this;
		return rest !== undefined && now - rest.since_ms >= AFTER_TURN && now - this.touched_ms >= AFTER_TOUCH;
	}

	private lookSoon(ms: number): void {
		if (this.isLooking || this.isOver) return;
		this.isLooking = true;
		this.cli.after(ms, () => {
			this.isLooking = false;
			void this.sayReady();
		});
	}

	private async sayReady(): Promise<void> {
		const { rest } = this;
		// Once it is connected, or a turn has ended, somebody looks again.
		if (rest === undefined || this.ready !== undefined || !this.isAnswering || this.isOver) return;
		let isFree = false;
		try {
			isFree = this.isRested() && (await this.cli.isFree());
		} catch {
			// The CLI can't say it just now.
		}
		if (this.rest !== rest || this.ready !== undefined) return;
		if (!isFree) return this.lookSoon(LOOK_AGAIN);
		// Nothing is queued any more, so the prompt that it went along with was pulled back.
		this.forget();
		if (this.inserted().length > 0) return this.lookSoon(LOOK_AGAIN);
		this.ready = this.word();
		this.say({ say: "ready", id: this.ready, ...rest });
	}
}
