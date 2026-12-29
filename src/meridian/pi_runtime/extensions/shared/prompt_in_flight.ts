import type { InputEvent } from "@earendil-works/pi-coding-agent";

/** An input handler can swallow a prompt, and then no run follows it. */
const LIMIT_MS = 30_000;

/**
 * A prompt was sent and its run has not started. Pi still says it is idle, and a run that
 * anything else starts in that gap makes Pi refuse the prompt and drop its text.
 *
 * Each extension is its own bundle, so each keeps its own copy, fed by Pi's `input` and
 * `agent_start`. An `input` handler that feeds it must never await: that widens the gap.
 */
export class PromptInFlight {
  private pending?: { until: number; source: InputEvent["source"] };

  inputReceived({ streamingBehavior, source }: InputEvent): void {
    // A prompt sent during a run joins that run, so no gap follows it.
    if (streamingBehavior === undefined) this.pending = { until: Date.now() + LIMIT_MS, source };
  }

  runStarted(): InputEvent["source"] | undefined {
    const source = this.pending?.source;
    this.pending = undefined;
    return source;
  }

  /** How much longer to hold off starting a run. 0 when no prompt is on its way. */
  msLeft(): number {
    return this.pending ? Math.max(0, this.pending.until - Date.now()) : 0;
  }
}
