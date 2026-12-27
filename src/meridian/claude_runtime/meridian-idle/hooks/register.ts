import type { ClassicHookInputs, EngineInterface, Register, Timer } from 'claude-code'

// Meridian's Claude idle sensor.
//
// This module senses host events and hands every policy decision to `meridian idle`:
//   idle    a main-loop turn finished        -> `idle arm` with the work still running, then one timer per stage
//   return  the user typed or sent something -> `idle return`, timers cancelled
//   permission  Claude still awaits approval -> `idle needs-permission`, with no state change
//   prompts   state reminder & keepwarm pings -> core owns state, wording, reply parsing, `min_warm_tokens` and `compact_min_tokens`
//   activity  a main-loop turn started or ended, or the session started -> `idle activity`, or the turn end's `idle arm`; also with idle off
//   waiting   a permission or AskUserQuestion dialog is open, in any loop -> `idle activity waiting`, and back once the last one closes
// Notifications and prompt policy belong to core; this file never sends a notification, reads
// meridian config or env, or writes under `~/.meridian`. Nothing here writes to the terminal: diagnostics go to the
// plugin's own `$.store` key `log`, and `/meridian-idle` prints them on request. `/keepwarm` toggles or sets keepwarm.

type Stage = 'push' | 'warn'
type PromptKind = 'ping' | 'reminder'

const STAGES: readonly Stage[] = ['push', 'warn']
const HARNESS = 'claude'
const COMMAND = 'meridian-idle'
const KEEPWARM_COMMAND = 'keepwarm'
const CLI_TIMEOUT_MS = 20_000
const LOG_LIMIT = 100
const EXCERPT_CHAR_CAP = 4_000
// One JSON argv entry stays below ~50 KiB even if every command code unit needs
// JSON's longest escape, well clear of Linux's 128 KiB per-argument limit.
const BACKGROUND_TASK_LIMIT = 16
const BACKGROUND_COMMAND_CHAR_CAP = 512
/** The box must be empty and untouched, and no turn ended, this long before a prompt starts a turn under the user. */
const QUIET_MS = 10_000
const HOLD_POLL_MS = 1_000
/** Why a prompt waited past `deadline`: ends the stretch's prompts. */
const COLD = 'the cache would be cold'
/** Matches core's prompt header so a hot reload between submit and turn.start still recognizes the prompt turn. */
const PROMPT_HEADER_RE = /^\[meridian-idle (keepwarm|state-reminder) ([0-9a-f]+)\]/

type Json = Record<string, unknown>
type BackgroundTask = NonNullable<ClassicHookInputs['Stop']['background_tasks']>[number]
type Activity = 'idle' | 'turn_active' | 'waiting'

/** A tool call whose verdict was `ask`. An ask goes to the mode's decider: auto mode's classifier draws nothing, so `open` waits for the dialog itself. */
type Ask = {
  /** Loop, tool and input: what `classic.PermissionRequest`, which names no call, is matched on. */
  key: string
  /** The loop that made the call; a loop's `turn.complete` drops its asks. */
  agentId: string | undefined
  open: boolean
}

/** One open stretch as the mod knows it: the ids `fire` needs, and the absolute stage times. */
type Armed = {
  session: string
  stretch: number
  anchor: number
  at: Partial<Record<Stage, number>>
  /** What core answered when each stage's timer fired, for `/meridian-idle`. */
  fired: Partial<Record<Stage, string>>
}

/** The prompt that was submitted and has not completed. Only one exists at a time. */
type Prompt = {
  nonce: string
  /** A reminder asks for writes, so its turn's tools are not denied. */
  kind: PromptKind
  /** The keepwarm slot taken, or 0 for a reminder sent with keepwarm off. */
  index: number
  /** `submitted`: no main-loop turn carrying the nonce has started yet. `running`: that turn is in flight (`turnId`). */
  phase: 'submitted' | 'running'
  turnId: string | undefined
  /** The user typed during the prompt's turn: tools are theirs to steer again. */
  userCame: boolean
}

type State = {
  /** Print mode or no surface: the whole session is ignored. */
  headless: boolean
  /** Headless, or idle is off for this session: only turn activity is reported. */
  inert: boolean
  /** Memoised `idle config --interactive` verdict. */
  gate: Promise<boolean> | undefined
  /** Locally cached keepwarm setting for quiet-hold checks without polling core; updated from config and keepwarm replies. */
  keepwarmOn: boolean
  armed: Armed | undefined
  timers: Timer[]
  /** The chained prompt's timer (pings 2 and on), kept apart so a compaction can cancel it alone. */
  promptTimer: Timer | undefined
  /** A main-conversation compaction is running: no prompt may start, since it would prefill a conversation about to be replaced. */
  compacting: boolean
  /** Main-conversation compactions that have landed; a wait that began before one is no longer due. */
  compactions: number
  /** Bumped by every user return. Async work compares it to detect that the user came back meanwhile. */
  epoch: number
  /** An `arm` reached core since the last `return`, so a `return` call has something to close. */
  mayBeOpen: boolean
  /** The current or upcoming main-loop turn was started by user input (prompt or slash command). */
  turnFromUser: boolean
  /** Serialises the short `meridian idle` calls so arm/return/fire reach core in hook order. */
  queue: Promise<unknown>
  log: string[]
  /** Last prompt typed by the human; tool results and injected hook turns never enter here. */
  lastUserText: string | undefined
  /** The main loop's in-flight background work, from the `Stop` that precedes its `turn.complete`. */
  stopTasks: BackgroundTask[] | undefined
  prompt: Prompt | undefined
  /** A main-loop turn is in flight (from its `turn.start` to its `turn.complete`). */
  running: boolean
  /** Calls asked of the person, by `tool_use_id`, until answered or resolved. */
  asks: Map<string, Ask>
  /** The activity Meridian last recorded (the turn end's `arm` records `idle`). A failed report leaves it, so the next edge sends again. */
  reported: Activity | undefined
  /** The last main-loop answer that was not a prompt's: a prompt turn's arm sends it, so the your-turn notice never reads the prompt's reply. */
  lastAnswer: string | undefined
  /** When the prompt box was last touched or a main-loop turn last ended, as `$.clock.now()` answered it; kept as the pending answer so hooks never wait on it. */
  lastActivity: Promise<number>
}

function newState(): State {
  return {
    headless: false,
    inert: false,
    gate: undefined,
    keepwarmOn: false,
    armed: undefined,
    timers: [],
    promptTimer: undefined,
    compacting: false,
    compactions: 0,
    epoch: 0,
    mayBeOpen: false,
    turnFromUser: false,
    queue: Promise.resolve(),
    log: [],
    lastUserText: undefined,
    stopTasks: undefined,
    prompt: undefined,
    running: false,
    asks: new Map(),
    reported: undefined,
    lastAnswer: undefined,
    lastActivity: Promise.resolve(Number.NEGATIVE_INFINITY),
  }
}

// -- small helpers ---------------------------------------------------------

function describeError(err: unknown): string {
  if (err instanceof Error) return err.message
  return String(err)
}

function isRecord(value: unknown): value is Json {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function asNumber(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined
}

function asPromptKind(value: unknown): PromptKind | undefined {
  return value === 'ping' || value === 'reminder' ? value : undefined
}

function capExcerpt(value: string | undefined): string | undefined {
  return value?.slice(0, EXCERPT_CHAR_CAP)
}

/** A prompt or command the user themselves sent. Injected origins (task-notification, peer, plugin, sdk, ...) are not returns. */
function isUserOrigin(origin: { kind: string } | undefined): boolean {
  return origin?.kind === 'composer' || origin?.kind === 'bridge'
}

function note($: EngineInterface, s: State, line: string): void {
  s.log.push(`${new Date().toISOString()} ${line}`)
  if (s.log.length > LOG_LIMIT) s.log.splice(0, s.log.length - LOG_LIMIT)
  $.store.set('log', s.log).catch(() => undefined)
}

function cancelTimers(s: State): void {
  for (const timer of s.timers) timer.cancel()
  s.timers = []
  s.promptTimer?.cancel()
  s.promptTimer = undefined
}

/** Records now as the last activity, without making the hook wait for the clock. */
function touched($: EngineInterface, s: State): void {
  s.lastActivity = $.clock.now()
  void s.lastActivity.catch(() => undefined)
}

function enqueue<T>(s: State, task: () => Promise<T>): Promise<T | undefined> {
  const run = s.queue.then(task).catch(() => undefined)
  s.queue = run
  return run
}

/** Runs `meridian idle <args>` in the session's environment and returns the parsed stdout (a JSON object or array). Never throws. */
async function cli($: EngineInterface, s: State, args: string[], { interactive = true } = {}): Promise<unknown> {
  try {
    const out = await $.process.run(['meridian', 'idle', ...args, ...(interactive ? ['--interactive'] : [])], { timeoutMs: CLI_TIMEOUT_MS })
    const text = out.stdout.trim()
    if (text === '') return { error: `no output (exit ${out.exitCode}): ${out.stderr.trim().slice(0, 200)}` }
    try {
      return JSON.parse(text)
    } catch {
      return { error: `unparseable output (exit ${out.exitCode}): ${text.slice(0, 200)}` }
    }
  } catch (err) {
    return { error: describeError(err) }
  }
}

/** The error text of a `cli` result, or undefined when it succeeded. */
function failure(reply: unknown): string | undefined {
  if (!isRecord(reply)) return Array.isArray(reply) ? undefined : 'unexpected reply'
  return typeof reply.error === 'string' ? reply.error : undefined
}

function who(armed: Pick<Armed, 'session' | 'stretch'>): string[] {
  return ['--harness', HARNESS, '--session', armed.session, '--stretch', String(armed.stretch)]
}

function label(prompt: Prompt): string {
  return prompt.kind === 'ping' ? `ping ${prompt.index}` : 'state reminder'
}

// -- activity: is a main-loop turn running, or a dialog waiting on the person? --

/** Tells Meridian a turn edge, whatever the idle config says: `spawn list` shows it. */
async function reportActivity($: EngineInterface, s: State, activity: Activity): Promise<void> {
  const problem = failure(await cli($, s, ['activity', activity, '--harness', HARNESS], { interactive: false }))
  if (problem === undefined) s.reported = activity
  else note($, s, `activity ${activity} failed: ${problem}`)
}

/** Any open dialog is a wait, a background subagent's after the main turn ended included: the person is the one holding it up. */
function currentActivity(s: State): Activity {
  for (const ask of s.asks.values()) if (ask.open) return 'waiting'
  return s.running ? 'turn_active' : 'idle'
}

/**
 * Queues a report of the activity the session is in when the queue reaches it, in hook order with the rest of the queue; it sends
 * nothing when Meridian already holds it, so quick flips collapse and a repeated edge or render costs no call. Never under print mode.
 */
function sync($: EngineInterface, s: State): void {
  if (s.headless) return
  void enqueue(s, async () => {
    const activity = currentActivity(s)
    if (activity !== s.reported) await reportActivity($, s, activity)
  })
}

/** Which call a dialog is for: `classic.PermissionRequest` names none, so loop, tool and input stand in for it. */
function askKey(agentId: string | undefined, tool: string, input: unknown): string {
  return JSON.stringify([agentId ?? null, tool, input])
}

function openDialog($: EngineInterface, s: State, ask: Ask | undefined): void {
  if (ask === undefined || ask.open) return
  ask.open = true
  sync($, s)
}

/** The call runs or resolved (allowed, denied, Esc, or settled with no dialog): whatever it asked is over. */
function resolved($: EngineInterface, s: State, id: string | undefined): void {
  if (id !== undefined && s.asks.delete(id)) sync($, s)
}

// -- gate: is this a primary TUI session with idle enabled? ----------------

async function checkGate($: EngineInterface, s: State): Promise<boolean> {
  const reply = await cli($, s, ['config', '--harness', HARNESS])
  const problem = failure(reply)
  if (problem !== undefined || !isRecord(reply)) {
    // Not memoised: a transient failure (meridian not on PATH yet) should not disable idle for the whole session.
    note($, s, `config failed: ${problem ?? 'unexpected reply'}`)
    s.gate = undefined
    return false
  }
  if (reply.enabled !== true) {
    s.inert = true
    note($, s, `inert: idle disabled (${typeof reply.reason === 'string' ? reply.reason : 'no reason given'})`)
    return false
  }
  s.keepwarmOn = reply.keepwarm === true
  note($, s, 'active: idle enabled')
  return true
}

function gate($: EngineInterface, s: State): Promise<boolean> {
  if (s.inert) return Promise.resolve(false)
  s.gate ??= checkGate($, s)
  return s.gate
}

// -- arm / adopt timers ----------------------------------------------------

function readSchedule(row: unknown): Armed['at'] {
  const at: Armed['at'] = {}
  if (!isRecord(row)) return at
  for (const stage of STAGES) {
    const when = asNumber(row[`${stage}_at`])
    if (when !== undefined) at[stage] = when
  }
  return at
}

/** Replaces the pending timers with one per stage in `armed.at`, at its absolute epoch-ms time. */
async function adopt($: EngineInterface, s: State, armed: Armed, epoch: number): Promise<void> {
  const now = await $.clock.now()
  if (s.epoch !== epoch) return // the user came back while we were waiting
  cancelTimers(s)
  s.armed = armed
  for (const stage of STAGES) {
    const when = armed.at[stage]
    if (when === undefined) continue
    s.timers.push(
      $.clock.after(Math.max(0, when - now), () => {
        void onTimer($, s, stage, armed, epoch)
      }),
    )
  }
  const plan = STAGES.filter(stage => armed.at[stage] !== undefined)
    .map(stage => `${stage}+${Math.round(((armed.at[stage] ?? now) - now) / 1000)}s`)
    .join(' ')
  note($, s, `armed stretch ${armed.stretch} anchor ${armed.anchor}: ${plan || 'no stages left'}`)
}

/** Rebuilds timers from the stored schedule of this session's open stretch (reload or resume), never from memory. */
async function recover($: EngineInterface, s: State, session: string, epoch: number): Promise<void> {
  const rows = await cli($, s, ['status', '--json'])
  if (!Array.isArray(rows)) {
    const problem = failure(rows)
    if (problem !== undefined) note($, s, `status failed: ${problem}`)
    return
  }
  const row = rows.find(
    candidate =>
      isRecord(candidate) &&
      candidate.harness === HARNESS &&
      candidate.session === session &&
      candidate.stretch_open === true,
  )
  if (!isRecord(row)) return
  const stretch = asNumber(row.stretch)
  const anchor = asNumber(row.anchor)
  if (stretch === undefined || anchor === undefined) return
  const done = isRecord(row.done) ? row.done : {}
  const at = readSchedule(row.schedule)
  for (const stage of STAGES) {
    if (done[stage] !== undefined) delete at[stage] // the stage already ran in this stretch
  }
  s.mayBeOpen = true
  const armed: Armed = { session, stretch, anchor, at, fired: {} }
  await adopt($, s, armed, epoch)
  const kw = await cli($, s, ['keepwarm', 'status', '--harness', HARNESS, '--session', session])
  if (failure(kw) === undefined && isRecord(kw)) {
    s.keepwarmOn = kw.on === true
    await scheduleFromReply($, s, armed, epoch, kw)
  }
}

/** Core's name for each kind of host background task. Core decides what each means for the push and the warning. */
const TASK_KINDS: Record<string, string> = { subagent: 'agent', workflow: 'agent', shell: 'shell', monitor: 'watcher' }

/** The work the main loop left running, as `idle arm --background-tasks` JSON. */
function backgroundTasks(tasks: BackgroundTask[]): string {
  return JSON.stringify(
    tasks.slice(0, BACKGROUND_TASK_LIMIT).map(task => {
      const shellCommand = task.type === 'shell' ? task.command : undefined
      const overCap = shellCommand !== undefined && shellCommand.length > BACKGROUND_COMMAND_CHAR_CAP
      return {
        kind: overCap ? 'other' : (TASK_KINDS[task.type] ?? 'other'),
        ...(shellCommand !== undefined && !overCap ? { command: shellCommand } : {}),
      }
    }),
  )
}

type ArmOptions = {
  assistantText: string | undefined
  tasks: BackgroundTask[] | undefined
  wake: boolean
  prompt: Prompt | undefined
  promptReply: string | undefined
  compactions: number
}

async function armTask(
  $: EngineInterface,
  s: State,
  epoch: number,
  opts: ArmOptions,
): Promise<boolean> {
  // Returns true once an arm's reply shows it recorded the turn's end; the caller reports it otherwise.
  if (!(await gate($, s))) return false
  let ended = false
  try {
    // Work still running does not stop the arm: core reads it and holds or delays the push.
    const session = await $.session.id()
    const args = ['arm', '--harness', HARNESS, '--session', session]
    if (opts.tasks !== undefined && opts.tasks.length > 0) args.push(`--background-tasks=${backgroundTasks(opts.tasks)}`)
    const userExcerpt = capExcerpt(s.lastUserText)
    const assistantExcerpt = capExcerpt(opts.assistantText)
    if (userExcerpt !== undefined) args.push(`--user-text=${userExcerpt}`)
    if (assistantExcerpt !== undefined) args.push(`--assistant-text=${assistantExcerpt}`)
    if (opts.wake) args.push('--wake')
    if (opts.prompt !== undefined) {
      args.push('--prompt-nonce', opts.prompt.nonce)
      if (opts.promptReply !== undefined) args.push(`--prompt-reply=${opts.promptReply}`)
    }
    const reply = await cli($, s, args)
    const problem = failure(reply)
    if (problem !== undefined || !isRecord(reply)) {
      note($, s, `arm failed: ${problem ?? 'unexpected reply'}`)
      return false
    }
    ended = reply.activity_error === undefined
    const stretch = asNumber(reply.stretch)
    const anchor = asNumber(reply.anchor)
    if (stretch === undefined || anchor === undefined) {
      // Core declined (role or idle gate): nothing is open, nothing to time.
      cancelTimers(s)
      s.armed = undefined
      note($, s, `arm declined${typeof reply.reason === 'string' ? ` (${reply.reason})` : ''}`)
      return ended
    }
    s.mayBeOpen = true
    if (s.epoch !== epoch) return ended // a return queued behind this arm closes the stretch; arm no timers for it
    const current = s.armed
    if (current !== undefined && current.session === session && current.stretch === stretch && current.anchor === anchor) {
      return ended // same stretch and anchor: core absorbed this arm (a duplicate turn); keep our timers
    }
    if (typeof reply.push_held === 'string') note($, s, `push held: ${reply.push_held}`)
    const at = readSchedule(reply)
    if (Object.keys(at).length === 0 && typeof reply.reason === 'string') {
      // An absorbed arm for a stretch we do not know yet carries no deadlines: take them from the store.
      await recover($, s, session, epoch)
      return ended
    }
    const armed: Armed = { session, stretch, anchor, at, fired: {} }
    await adopt($, s, armed, epoch)
    if (reply.prompt_action === 'schedule') {
      await scheduleFromReply($, s, armed, epoch, reply)
    } else if (reply.prompt_action === 'compact') {
      void compactNow(
        $,
        s,
        opts.prompt,
        epoch,
        opts.compactions,
        asNumber(reply.compact_deadline_ms),
        typeof reply.compact_instructions === 'string' ? reply.compact_instructions : undefined,
      )
    } else if (reply.prompt_action === 'end' && typeof reply.end_reason === 'string') {
      note($, s, `this stretch's prompts are over: ${reply.end_reason}`)
    }
  } catch (err) {
    note($, s, `arm error: ${describeError(err)}`)
  }
  return ended
}

// -- keepwarm ---------------------------------------------------------------

async function keepwarmCommand($: EngineInterface, s: State, action: 'status' | 'on' | 'off' | 'toggle'): Promise<string> {
  const reply = await cli($, s, ['keepwarm', action, '--harness', HARNESS, '--session', await $.session.id()])
  const problem = failure(reply)
  if (problem !== undefined || !isRecord(reply)) {
    note($, s, `keepwarm ${action} failed: ${problem ?? 'unexpected reply'}`)
    return `keepwarm: ${s.keepwarmOn ? 'on' : 'off'} (status unavailable)`
  }
  s.keepwarmOn = reply.on === true
  return `keepwarm: ${s.keepwarmOn ? 'on' : 'off'}, ${asNumber(reply.sent) ?? 0}/${asNumber(reply.limit) ?? 3} pings this stretch`
}

async function endPromptsTask($: EngineInterface, s: State, armed: Pick<Armed, 'session' | 'stretch'>, why: string): Promise<void> {
  const problem = failure(await cli($, s, ['keepwarm', 'end', ...who(armed), `--reason=${why}`]))
  note($, s, problem !== undefined ? `keepwarm end failed: ${problem}` : `this stretch's prompts are over: ${why}`)
}

/**
 * Resolves undefined once the prompt box is empty and nothing has touched it or ended a turn for `QUIET_MS`; otherwise why the prompt must not go.
 * Checks only local signals so holding for the user never spawns `meridian` subprocesses on the poll tick.
 */
async function holdForUser(
  $: EngineInterface,
  s: State,
  epoch: number,
  deadline: number,
  stillDue: () => boolean,
): Promise<string | undefined> {
  const RETURNED = 'the user returned'
  const RUNNING = 'a turn is running'
  if (s.running) return RUNNING
  for (;;) {
    if (s.epoch !== epoch) return RETURNED
    if (!stillDue()) return 'nothing is due this stretch: its prompts are over or keepwarm is off'
    const now = await $.clock.now()
    if (now >= deadline) return COLD
    if (!s.compacting) {
      const activeAt = await s.lastActivity
      const { text } = await $.prompt.read()
      if (s.epoch !== epoch) return RETURNED
      if (!s.compacting && text === '' && now - activeAt >= QUIET_MS) return s.running ? RUNNING : undefined
    }
    await $.clock.sleep(HOLD_POLL_MS)
  }
}

async function readContextTokens($: EngineInterface): Promise<number | undefined> {
  try {
    const tokens = (await $.session.usage()).context.tokens
    return asNumber(tokens)
  } catch {
    return undefined
  }
}

/**
 * Waits for a quiet prompt box, then claims and submits the next due prompt from core.
 * Runs outside the CLI queue while waiting; the final claim runs on the queue.
 */
async function runPrompt(
  $: EngineInterface,
  s: State,
  armed: Armed,
  epoch: number,
  kind: PromptKind,
  deadline: number,
  compactions: number,
): Promise<void> {
  try {
    let tokens: number | undefined
    for (;;) {
      const held = await holdForUser(
        $,
        s,
        epoch,
        deadline,
        () => s.compactions === compactions && (kind === 'reminder' || s.keepwarmOn),
      )
      if (held !== undefined && held !== COLD) {
        note($, s, `${kind} skipped: ${held}`)
        return
      }
      const activity = s.lastActivity
      tokens = await readContextTokens($)
      // A draft edit or turn end while the host looked up usage invalidates the quiet check.
      // Too late to send, core still decides: it ends the stretch's prompts, or leaves a small session's owed.
      if (held === COLD || s.lastActivity === activity) break
    }
    const claimReply = await enqueue(s, async () => {
      // A newer arm moved core's deadline and set its own timer, so this claim would answer for that prompt.
      if (s.armed !== armed || s.epoch !== epoch || s.running || s.compacting || s.compactions !== compactions) return undefined
      const args = ['keepwarm', 'claim', ...who(armed), '--can-compact']
      if (tokens !== undefined) args.push('--context-tokens', String(Math.floor(tokens)))
      return cli($, s, args)
    })
    if (claimReply === undefined || s.epoch !== epoch) return
    const problem = failure(claimReply)
    if (problem !== undefined || !isRecord(claimReply)) {
      note($, s, `${kind} claim failed: ${problem ?? 'unexpected reply'}`)
      return
    }
    if (typeof claimReply.compact_skip_reason === 'string') {
      note($, s, `compaction not offered: ${claimReply.compact_skip_reason}`)
    }
    if (claimReply.action === 'end') {
      if (typeof claimReply.reason === 'string') note($, s, `this stretch's prompts are over: ${claimReply.reason}`)
      return
    }
    if (claimReply.action !== 'send') {
      if (typeof claimReply.reason === 'string') note($, s, `${kind} skipped: ${claimReply.reason}`)
      return
    }
    if (typeof claimReply.nonce !== 'string' || typeof claimReply.text !== 'string') {
      note($, s, `${kind} claim returned incomplete payload`)
      return
    }
    const prompt: Prompt = {
      nonce: claimReply.nonce,
      kind: asPromptKind(claimReply.kind) ?? kind,
      index: asNumber(claimReply.slot) ?? 0,
      phase: 'submitted',
      turnId: undefined,
      userCame: false,
    }
    // A prompt still unmatched never started (its queue was cleared): this one replaces it, and its slot stays spent.
    s.prompt = prompt
    try {
      const result = await $.prompt.submit({ text: claimReply.text })
      if (result.drop !== undefined && s.prompt === prompt && prompt.phase === 'submitted') {
        s.prompt = undefined
        note($, s, `${label(prompt)} dropped: ${result.drop}`)
      }
    } catch (err) {
      if (s.prompt === prompt && prompt.phase === 'submitted') s.prompt = undefined
      note($, s, `${label(prompt)} failed: ${describeError(err)}`)
    }
  } catch (err) {
    note($, s, `${kind} error: ${describeError(err)}`)
  }
}

/** Schedules the chained prompt timer core requested (`next_prompt_at` / `prompt_cold_at`). */
async function scheduleFromReply($: EngineInterface, s: State, armed: Armed, epoch: number, reply: Json): Promise<void> {
  const nextAt = asNumber(reply.next_prompt_at)
  const coldAt = asNumber(reply.prompt_cold_at)
  const kind = asPromptKind(reply.prompt_kind)
  if (nextAt === undefined || coldAt === undefined || kind === undefined) return
  const now = await $.clock.now()
  if (s.epoch !== epoch || s.armed !== armed) return
  const delay = Math.max(0, nextAt - now)
  const compactions = s.compactions
  s.promptTimer?.cancel()
  s.promptTimer = $.clock.after(delay, () => {
    if (s.armed === armed && s.epoch === epoch) void runPrompt($, s, armed, epoch, kind, coldAt, compactions)
  })
  note($, s, `${kind === 'reminder' ? 'state reminder' : 'keepwarm ping'} in ${Math.round(delay / 1000)}s`)
}

/**
 * Compacts the conversation the reminder just brought up to date, once the box has been quiet.
 * Runs outside the CLI queue: a compaction takes a minute and must not hold `return` or `fire` behind it.
 */
async function compactNow(
  $: EngineInterface,
  s: State,
  prompt: Prompt | undefined,
  epoch: number,
  compactions: number,
  deadline: number | undefined,
  instructions: string | undefined,
): Promise<void> {
  try {
    if (prompt?.userCame) return note($, s, 'compact-now skipped: the user returned')
    if (deadline === undefined) {
      return note($, s, 'compact-now skipped: no usable lead or warn_minutes')
    }
    const held = await holdForUser($, s, epoch, deadline, () => s.compactions === compactions)
    if (held !== undefined) return note($, s, `compact-now skipped: ${held}`)
    const result = await $.session.compact(instructions !== undefined ? { instructions } : {})
    note($, s, result.skip === undefined ? 'compacted' : `compaction skipped: ${result.skip}`)
  } catch (err) {
    note($, s, `compaction failed: ${describeError(err)}`)
  }
}

// -- return ----------------------------------------------------------------

async function returnTask($: EngineInterface, s: State, sessionId: Promise<string | undefined>): Promise<void> {
  if (!s.mayBeOpen) return // no arm reached core since the last return: nothing to close, skip the ~1 s call
  const session = await sessionId
  if (session === undefined) return
  s.mayBeOpen = false
  const reply = await cli($, s, ['return', '--harness', HARNESS, '--session', session, '--user-prompt'])
  const problem = failure(reply)
  if (problem !== undefined) {
    s.mayBeOpen = true
    note($, s, `return failed: ${problem}`)
  } else if (isRecord(reply) && reply.stretch_closed === true) {
    note($, s, 'return: stretch closed')
  }
}

// -- permission prompt -----------------------------------------------------

async function needsPermissionTask($: EngineInterface, s: State, message: string): Promise<void> {
  try {
    const reply = await cli($, s, [
      'needs-permission', '--harness', HARNESS, `--message=${message}`,
    ])
    const problem = failure(reply)
    if (problem !== undefined) note($, s, `needs-permission failed: ${problem}`)
  } catch (err) {
    note($, s, `needs-permission error: ${describeError(err)}`)
  }
}

/** The user is back. Cancels timers at once (synchronously), then closes the stretch in core. */
function userReturned($: EngineInterface, s: State): void {
  s.epoch += 1
  s.turnFromUser = true
  cancelTimers(s)
  s.armed = undefined
  if (s.prompt !== undefined) s.prompt.userCame = true
  // Read the id now, not when the queued call runs: `/clear` changes it in between.
  const sessionId = $.session.id().catch(() => undefined)
  void enqueue(s, () => returnTask($, s, sessionId))
}

// -- timers -----------------------------------------------------------------

async function onTimer($: EngineInterface, s: State, stage: Stage, armed: Armed, epoch: number): Promise<void> {
  try {
    if (s.armed !== armed || s.epoch !== epoch) return
    const args = ['fire', stage, ...who(armed), '--anchor', String(armed.anchor)]
    const reply = await enqueue(s, () => cli($, s, args))
    const problem = failure(reply)
    if (problem !== undefined || !isRecord(reply)) {
      note($, s, `fire ${stage} failed: ${problem ?? 'unexpected reply'}`)
      return
    }
    note($, s, `fire ${stage}: ${String(reply.decision)} (${String(reply.reason)})`)
    armed.fired[stage] = reply.decision === 'act' ? 'act' : `skip: ${String(reply.reason)}`
    if (stage === 'warn' && reply.decision === 'act') {
      if (reply.prompt_action === 'send') {
        const kind = asPromptKind(reply.prompt_kind)
        const coldAt = asNumber(reply.prompt_cold_at)
        if (kind !== undefined && coldAt !== undefined) {
          void runPrompt($, s, armed, epoch, kind, coldAt, s.compactions)
        }
      } else if (reply.prompt_action === 'end' && typeof reply.end_reason === 'string') {
        note($, s, `this stretch's prompts are over: ${reply.end_reason}`)
      } else if (reply.prompt_action === undefined) {
        note($, s, 'warn: core returned no prompt_action; skipping prompt')
      }
    }
  } catch (err) {
    note($, s, `timer ${stage} error: ${describeError(err)}`)
  }
}

// -- session start ---------------------------------------------------------

async function startTask($: EngineInterface, s: State, epoch: number): Promise<void> {
  if (!(await gate($, s))) return
  try {
    await $.command.register({ name: COMMAND, description: 'Show Meridian idle stretch and timers' })
    await $.command.register({ name: KEEPWARM_COMMAND, description: 'Toggle keepwarm, or pass on|off' })
  } catch (err) {
    note($, s, `command registration failed: ${describeError(err)}`)
  }
  try {
    await recover($, s, await $.session.id(), epoch)
  } catch (err) {
    note($, s, `recover error: ${describeError(err)}`)
  }
}

// -- /meridian-idle --------------------------------------------------------

async function statusText($: EngineInterface, s: State): Promise<string> {
  // The host already prefixes a plugin command's output with the plugin's name.
  if (s.inert) return 'inactive for this session'
  const now = await $.clock.now()
  const lines: string[] = []
  const armed = s.armed
  if (armed === undefined) {
    lines.push('no stretch armed')
  } else {
    lines.push(`stretch ${armed.stretch}, anchor ${armed.anchor}`)
    for (const stage of STAGES) {
      const when = armed.at[stage]
      if (when === undefined) continue
      const fired = armed.fired[stage]
      const timing = fired !== undefined ? `fired (${fired})` : when <= now ? 'due' : `in ${Math.round((when - now) / 1000)}s`
      lines.push(`  ${stage.padEnd(7)} ${timing}`)
    }
  }
  lines.push(await keepwarmCommand($, s, 'status'))
  if (s.log.length > 0) {
    lines.push('log:')
    for (const line of s.log.slice(-8)) lines.push(`  ${line}`)
  }
  return lines.join('\n')
}

// -- registration ----------------------------------------------------------

export const register: Register = on => {
  const s = newState()

  on('session.start', async ($, e, next) => {
    if (e.isInteractive === false || e.surface === null) {
      s.headless = true
      s.inert = true
    } else {
      // Off the startup path: `meridian` takes about a second.
      const epoch = s.epoch
      sync($, s)
      void enqueue(s, () => startTask($, s, epoch))
    }
    return next(e)
  })

  // Subagent, teammate and compaction-fork turns raise turn.start too, with agentId set. Only the main loop's
  // start retires the Stop list that its own turn.complete will use.
  on('turn.start', async ($, e, next) => {
    if (e.agentId === undefined) {
      s.stopTasks = undefined
      s.running = true
      sync($, s)
      // The prompt may queue behind a running turn, so its turn is found by the nonce in its text, not by order.
      // Matching the header also recovers prompt identity after a hot reload between submit and turn.start.
      const prompt = s.prompt
      if (prompt?.phase === 'submitted' && e.text.includes(prompt.nonce)) {
        prompt.phase = 'running'
        prompt.turnId = e.turnId
      } else {
        const match = PROMPT_HEADER_RE.exec(e.text.trimStart())
        if (match !== null) {
          s.prompt = {
            nonce: match[2] ?? '',
            kind: match[1] === 'keepwarm' ? 'ping' : 'reminder',
            index: 0,
            phase: 'running',
            turnId: e.turnId,
            userCame: false,
          }
        }
      }
    }
    return next(e)
  })

  // The main loop's Stop fires just before its turn.complete and is the only place the host lists background work.
  on('classic.Stop', async ($, e, next) => {
    s.stopTasks = e.background_tasks
    return next(e)
  })

  on('turn.complete', async ($, e, next) => {
    // A subagent's turn carries agentId; only the main loop's end is the user-visible idle.
    // A loop's end closes the dialogs it left open: an Esc on the turn drops them.
    for (const [id, ask] of s.asks) if (ask.agentId === e.agentId) s.asks.delete(id)
    if (e.agentId === undefined) {
      s.running = false
      touched($, s)
    }
    if (e.agentId === undefined && !s.inert) {
      const epoch = s.epoch
      const compactions = s.compactions // read at the turn's end, so a compaction landing during the arm still counts
      const tasks = s.stopTasks
      s.stopTasks = undefined
      const fromUser = s.turnFromUser
      s.turnFromUser = false
      const prompt = s.prompt?.turnId === e.turnId ? s.prompt : undefined
      if (prompt !== undefined) {
        s.prompt = undefined
        if (e.reason !== 'answer') note($, s, `${label(prompt)} ended: ${e.reason}`)
      } else {
        s.lastAnswer = e.answer
      }
      void enqueue(s, async () => {
        const armed = await armTask($, s, epoch, {
          // The prompt's reply must not become the your-turn notice's excerpt.
          assistantText: prompt !== undefined ? s.lastAnswer : e.answer,
          tasks,
          wake: prompt === undefined && !fromUser,
          prompt,
          promptReply: prompt !== undefined && e.reason === 'answer' ? e.answer : undefined,
          compactions,
        })
        if (armed) s.reported = 'idle'
      })
    }
    // Runs after the arm: reports the end when the arm did not record it (idle off, or a failed, timed-out or skipped arm), and a
    // subagent's dialog still open puts `waiting` back over the arm's `idle`.
    sync($, s)
    return next(e)
  })

  on('classic.Notification', async ($, e, next) => {
    if (!s.inert && e.notification_type === 'permission_prompt') {
      // This signal is independent of the idle timeline: do not queue it behind state calls.
      void needsPermissionTask($, s, e.message)
    }
    return next(e)
  })

  on('prompt.submit', async ($, e, next) => {
    if (!s.inert && isUserOrigin(e.origin)) {
      s.lastUserText = e.text
      userReturned($, s)
    }
    return next(e)
  })

  // While the ping's turn runs the user is away and only asked to keep the cache warm, not to resume work.
  on('tool.check', async ($, e, next) => {
    const prompt = s.prompt
    // Other plugins' permission queries carry no tool_use_id and are neither calls to deny nor asks of the person.
    // The reminder turn may write the work item, so only a ping's turn is denied.
    if (e.tool_use_id !== undefined && e.agentId === undefined && e.isReadOnly !== true && prompt?.phase === 'running' && prompt.kind === 'ping' && !prompt.userCame) {
      return {
        decision: 'deny',
        reason:
          'The user is away. meridian-idle only asked you to keep the cache warm: reply briefly and change nothing. To stop waiting for the user and let the cache go cold, reply with exactly stop-waiting.',
      }
    }
    const verdict = await next(e)
    if (e.tool_use_id !== undefined && verdict.decision === 'ask') s.asks.set(e.tool_use_id, { key: askKey(e.agentId, e.tool, e.input), agentId: e.agentId, open: false })
    return verdict
  })

  // -- waiting: a dialog asks the person ---------------------------------------
  // Render hooks run per draw and repeat: they only record the edge, and hand the drawing back untouched.

  on('classic.PermissionRequest', async ($, e, next) => {
    const key = askKey(e.agent_id, e.tool_name, e.tool_input)
    for (const ask of s.asks.values()) {
      if (!ask.open && ask.key === key) {
        openDialog($, s, ask)
        break
      }
    }
    return next(e)
  })
  on('ui.render', { component: 'AskUserQuestion' }, ($, e, next) => {
    openDialog($, s, s.asks.get(e.requestId))
    return next(e)
  })
  on('ui.render', { component: 'ToolUse' }, ($, e, next) => {
    if (e.props.isRunning) resolved($, s, e.props.tool_use_id)
    return next(e)
  })
  on('ui.render', { component: 'ToolGroup' }, ($, e, next) => {
    for (const call of e.props.calls) if (call.isRunning) resolved($, s, call.tool_use_id)
    return next(e)
  })
  on('tool.call', async ($, e, next) => {
    try {
      return await next(e)
    } finally {
      resolved($, s, e.tool_use_id)
    }
  })
  on('classic.PostToolUse', async ($, e, next) => {
    resolved($, s, e.tool_use_id)
    return next(e)
  })
  on('classic.PostToolUseFailure', async ($, e, next) => {
    resolved($, s, e.tool_use_id)
    return next(e)
  })

  // The user touching the prompt box: typing and deletion arrive as prompt.edit, every other write as prompt.change.
  // Both run per edit, so they only record the time.
  on('prompt.edit', async ($, e, next) => {
    touched($, s)
    return next(e)
  })
  on('prompt.change', async ($, e, next) => {
    touched($, s)
    return next(e)
  })

  // Typed slash commands never reach prompt.submit. `/meridian-idle` and `/keepwarm` do not count as a return.
  on('command.run', { command: COMMAND }, async ($, e, next) => {
    void next
    if (e.args.trim() !== '') return { text: 'usage: /meridian-idle\nkeepwarm: /keepwarm [on|off]' }
    return { text: await statusText($, s) }
  })

  on('command.run', { command: KEEPWARM_COMMAND }, async ($, e, next) => {
    void next
    const word = e.args.trim()
    if (word !== '' && word !== 'on' && word !== 'off') {
      return { text: 'usage: /keepwarm [on|off]' }
    }
    const action = word === '' ? 'toggle' : word
    const line = await enqueue(s, () => keepwarmCommand($, s, action))
    return { text: line ?? `keepwarm: ${s.keepwarmOn ? 'on' : 'off'}` }
  })

  on('command.run', async ($, e, next) => {
    if (!s.inert && e.command !== COMMAND && e.command !== KEEPWARM_COMMAND && isUserOrigin(e.origin)) {
      s.lastUserText = `/${e.command}${e.args ? ` ${e.args}` : ''}`
      userReturned($, s)
    }
    return next(e)
  })

  // A compaction replaces the conversation the prompts were keeping cached, so a prompt now would prefill the new summary
  // and add a turn. `precompute` only computes a summary to keep; nothing is replaced yet. A manual /compact has already
  // counted as a return (its command.run), so this acts on the auto and plugin compactions of a still-armed stretch.
  on('session.compact', async ($, e, next) => {
    const armed = s.armed
    if (s.inert || e.agentId !== undefined || e.trigger === 'precompute') return next(e)
    s.compacting = true
    let result: Awaited<ReturnType<typeof next>>
    try {
      result = await next(e)
    } finally {
      s.compacting = false
    }
    if ('messages' in result) {
      s.compactions += 1
      if (armed !== undefined) {
        s.promptTimer?.cancel()
        s.promptTimer = undefined
        void enqueue(s, () => endPromptsTask($, s, armed, `compaction (${e.trigger})`))
      }
    }
    return result
  })

  on('session.end', async ($, e, next) => {
    s.epoch += 1
    cancelTimers(s)
    s.armed = undefined
    s.asks.clear()
    sync($, s)
    return next(e)
  })
}
