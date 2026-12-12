import type { MeridianIdleStretch } from '../types/meridian-idle'

// The pieces of the idle prompts that need no host. Orchestration (timers, quiet window, turn matching) is in register.ts.

/** Pings per stretch when core does not send `keepwarm_pings`. Three keep a 1-hour cache warm for about 3.5 hours for less than one rebuild. */
export const DEFAULT_PINGS = 3

export type Stretch = MeridianIdleStretch

export const FRESH: Stretch = { on: false, session: '', stretch: 0, sent: 0, limit: DEFAULT_PINGS, lead: 0, warned: false, reminder: false }

const STOP = 'stop-waiting'
const COMPACT = 'compact-now'

/** agy's copy is `prompt_text` in `lib/harness/agy/idle.py` (it asks the model to restart the watcher, since agy's idle turns can use tools): change them together. */
export function pingText(nonce: string): string {
  return (
    `[meridian-idle keepwarm ${nonce}]\n\n` +
    'Waiting for the user, keeping warm. To stop, reply with exactly stop-waiting and nothing else: ' +
    "that ends this stretch's pings, so you stop waiting for the user and accept the cache going cold before they return."
  )
}

/**
 * agy's copy (`prompt_text` in `lib/harness/agy/idle.py`) mirrors this wording: change them together.
 * `stop-waiting` is offered only with keepwarm on: with it off there are no pings to stop.
 */
export function reminderText(nonce: string, keepwarmOn: boolean, compactOffered: boolean): string {
  const task =
    `[meridian-idle state-reminder ${nonce}]\n\n` +
    'This turn keeps your prompt cache warm while the user is away; it is about to expire. ' +
    'Run `meridian work show`. If this session has a work item, update its recorded state in place: status, decisions with ' +
    'their reasons, open questions, promises to other sessions, where you stopped. If nothing changed, or there is no work item, ' +
    'write nothing.'
  const choices: string[] = []
  if (compactOffered) {
    choices.push(
      `- ${COMPACT}: what you need to resume is recorded, or fits in the compaction summary. Meridian compacts the conversation now, ` +
      'while the cache is warm, and the user returns to a small context. Choose it only after the update above.',
    )
  }
  if (keepwarmOn) choices.push(`- ${STOP}: ends this stretch's pings; you accept the cache going cold before the user returns.`)
  if (choices.length === 0) return task
  return task + ' Then end your reply with a last line that is exactly one of:\n' +
    [...choices, '- anything else: keep waiting with the conversation as it is.'].join('\n')
}

/** What the model is told to keep through a `compact-now` compaction: a work item, if any, already holds the rest. */
export const COMPACT_INSTRUCTIONS =
  'If the session has a work item (`meridian work show`), it holds the current state of the work; do not repeat it. Keep what it does not: ' +
  "the user's latest requests in their own words, anything not yet recorded there, and what is needed to pick up " +
  'where the conversation stopped.'

export type Choice = typeof COMPACT | typeof STOP

const QUOTES: ReadonlyArray<readonly [string, string]> = [
  ["'", "'"],
  ['"', '"'],
  ['‘', '’'],
  ['“', '”'],
  ['`', '`'],
]

/** The reply's last non-empty line, alone or inside one pair of quotes or backticks, when it is a choice; `stop-waiting.` is not one. */
export function parseChoice(answer: string): Choice | undefined {
  const line = answer.trim().split('\n').at(-1)?.trim() ?? ''
  const pair = QUOTES.find(([open, close]) => line.length >= 2 && line.startsWith(open) && line.endsWith(close))
  const word = pair === undefined ? line : line.slice(pair[0].length, line.length - pair[1].length)
  return word === STOP || word === COMPACT ? word : undefined
}
