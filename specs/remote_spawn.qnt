// A spawn on another machine: the journals of the machine that asked (the parent) and of the one
// that runs it (the target), and the connections between them. Each request is a connection of its own.
module remote_spawn {
  type Side = Parent | Target
  // What holds the design together. A scenario leaves one out and shows what breaks.
  type Rule =
    // Facts that are on disk before anything is done or said because of them.
    | AskedKept | CancelKept | EndKept | GiveUpKept | ToldKept
    | AcceptedKept | StartedKept | CancelTakenKept | TakenKept
    // What the two sides do.
    | OneInputPerKey | AskUntilAnswered | LatestIsHeard | OnlyAnswersSettle | RefusalRemembered
    | FailOnlyUnsent | GiveUpCancels
    | TrustWhenDone | RecordsByMachine | DrainRefuses | DrainCountsAll | HubEndsNothing
    | KeepWhatIsOwed | ForgetInQuiet
    // After either was set back to an older copy.
    | AskAfterReturn | OweAgain

  type Machine = { up: bool, key: int, trusts: int, draining: bool } // `trusts`: a key of the other's, 0 for none
  // The parent's record of a spawn. `Reported`, `NeverRan` and `Gone` are ends, told to the agent that asked.
  type AskedPhase = NotAsked | Open | Reported | NeverRan | Gone
  type CancelState = NoCancel | CancelOwed | CancelDone
  // `there`: the target has said that it has it, so nobody asks for it again.
  type Asked = { phase: AskedPhase, input: int, cancel: CancelState, told: bool, there: bool }
  // The target's. `Never` is a refusal, or a cancel that came first or before the start. `Ended` owes a report.
  type SpawnPhase = Unknown | Never | Accepted | Running | Ended | Taken
  type Spawn = { phase: SpawnPhase, input: int, cancelled: bool }

  // `Known`: what became of the start that you have accepted?
  // `Report` is only of a spawn that is over. How one stands before that goes the same way, and comes with the answers to
  // `Known` and `Cancel` too, but it is news: neither side journals it, owes it or ends anything by it, so it isn't here.
  type Request = Start(int) | Known | Cancel | Report
  type Kind = StartKind | KnownKind | CancelKind | ReportKind
  type Answer = NoAnswer | HaveIt | WontRun | GotIt
  type Connection = {
    n: int, id: int, request: Request, callerKey: int, calleeKey: int, answer: Answer,
    waiting: bool, // whether the caller still is there to hear the answer
    isOld: bool // the target has been away since it answered
  }
  type HubWord = SaysThere | SaysAway | SaysRevoked | SaysRemoved
  // What happened, which no machine knows. Only invariants read it. A side that is set back has forgotten, and so has
  // everyone on it, so what is counted here for that side begins anew. `wontStart`: the parent was told that it doesn't from then on.
  type Seen = {
    asked: bool, input: int, started: int, ranWith: int, ends: int, reports: int, notices: int,
    cancelled: bool, gaveUp: bool, wontStart: bool, startedAfterThat: bool, settled: bool, forgotten: bool, setBack: Set[Side]
  }
  type Bounds = { connections: int, keys: int, returns: int } // of the search, not of the design
  type State = {
    parent: Machine, target: Machine, hub: HubWord,
    asked: int -> Asked, askedOnDisk: int -> Asked,
    spawns: int -> Spawn, spawnsOnDisk: int -> Spawn,
    unsent: Set[int], heard: Set[(int, Kind)], // memory of the parent
    net: Set[Connection], sent: Set[(int, Kind)],
    seen: int -> Seen, wronged: bool, tookDraining: bool, returns: int, without: Set[Rule], most: Bounds
  }
  var s: State

  pure val noAsked: Asked = { phase: NotAsked, input: 0, cancel: NoCancel, told: false, there: false }
  pure val noSpawn: Spawn = { phase: Unknown, input: 0, cancelled: false }
  pure val nothingSeen: Seen = {
    asked: false, input: 0, started: 0, ranWith: 0, ends: 0, reports: 0, notices: 0,
    cancelled: false, gaveUp: false, wontStart: false, startedAfterThat: false, settled: false, forgotten: false, setBack: Set()
  }
  pure def keeps(t: State, rule: Rule): bool = not(t.without.contains(rule))
  pure def machine(t: State, side: Side): Machine = match side { | Parent => t.parent | Target => t.target }
  pure def other(side: Side): Side = match side { | Parent => Target | Target => Parent }
  pure def setMachine(t: State, side: Side, m: Machine): State = match side {
    | Parent => { ...t, parent: m } | Target => { ...t, target: m }
  }
  // A line of a journal. Without its rule it is only in memory, which a kill takes away.
  pure def keepAsked(t: State, rule: Rule, i: int, a: Asked): State = {
    ...t, asked: t.asked.put(i, a),
    askedOnDisk: if (keeps(t, rule)) t.askedOnDisk.put(i, a) else t.askedOnDisk
  }
  pure def keepSpawn(t: State, rule: Rule, i: int, a: Spawn): State = {
    ...t, spawns: t.spawns.put(i, a),
    spawnsOnDisk: if (keeps(t, rule)) t.spawnsOnDisk.put(i, a) else t.spawnsOnDisk
  }
  // Not on disk. It is for requests that were sent before it, and those die with the process that
  // remembers it, since a connection does. Whether to ask later is in the parent's journal.
  pure def refuse(t: State, i: int): State =
    if (keeps(t, RefusalRemembered)) { ...t, spawns: t.spawns.setBy(i, x => { ...x, phase: Never }) } else t
  pure def note(t: State, i: int, change: Seen => Seen): State =
    { ...t, seen: t.seen.set(i, change(t.seen.get(i))) }
  // An end, which the agent that asked is told as it would be of a local spawn.
  pure def end(t: State, rule: Rule, i: int, a: Asked): State =
    note(keepAsked(t, rule, i, a), i, x => { ...x, ends: x.ends + 1 })

  // Any end but giving up is the end of a cancel too.
  pure def withoutCancel(a: Asked): Asked =
    { ...a, cancel: if (a.cancel == CancelOwed) CancelDone else a.cancel }

  pure def kind(r: Request): Kind = match r { | Start(_) => StartKind | Known => KnownKind | Cancel => CancelKind | Report => ReportKind }
  pure def caller(r: Request): Side = match r { | Report => Target | _ => Parent }
  pure def owes(phase: SpawnPhase): bool = Set(Accepted, Running, Ended).contains(phase)
  pure def drained(t: State, side: Side): bool = and {
    machine(t, side).draining,
    match side {
      | Parent => t.asked.keys().forall(i => t.asked.get(i).phase != Open or not(keeps(t, DrainCountsAll)))
      // A report to a machine that isn't trusted can't be sent. Once it is trusted again, it counts again.
      | Target => t.spawns.keys().forall(i => {
          val phase = t.spawns.get(i).phase
          if (keeps(t, DrainCountsAll)) not(owes(phase)) or (phase == Ended and t.target.trusts == 0)
          else phase != Running
        })
    }
  }

  // ---- connections ----

  // Whoever owes something asks until it is answered; nothing else is ever sent.
  pure def isDue(t: State, i: int, r: Request): bool = {
    val a = t.asked.get(i)
    and {
      match r {
        | Start(v) => a.phase == Open and a.cancel == NoCancel and a.input == v and not(a.there)
        | Known => a.phase == Open and a.cancel == NoCancel and a.there and keeps(t, AskAfterReturn)
        | Cancel => a.cancel == CancelOwed and Set(Open, Gone).contains(a.phase)
        | Report => t.spawns.get(i).phase == Ended
      },
      not(t.heard.contains((i, kind(r)))),
      keeps(t, AskUntilAnswered) or not(t.sent.contains((i, kind(r))))
    }
  }
  // Each side requires the key of a machine that it trusts, so there is a connection only if both do.
  pure def canSend(t: State, i: int, r: Request): bool = {
    val from = machine(t, caller(r))
    val callee = machine(t, other(caller(r)))
    from.up and callee.up and from.trusts == callee.key and callee.trusts == from.key
      and isDue(t, i, r) and t.net.size() < t.most.connections
  }
  pure def sendNow(t: State, i: int, r: Request): State = {
    val unused = 1.to(4).exclude(t.net.map(d => d.n))
    val c = {
      n: unused.fold(4, (x, y) => if (y < x) y else x), id: i, request: r, answer: NoAnswer,
      callerKey: machine(t, caller(r)).key, calleeKey: machine(t, other(caller(r))).key, waiting: true, isOld: false
    }
    // It listens to one connection for each spawn, the last. What it asked before may still arrive.
    pure def isEarlier(d: Connection): bool =
      d.id == i and caller(d.request) == caller(r) and keeps(t, LatestIsHeard)
    val before = t.net.filter(d => not(isEarlier(d)) or d.answer == NoAnswer)
      .map(d => if (isEarlier(d)) { ...d, waiting: false } else d)
    val u = { ...t, net: before.union(Set(c)),
      // Only what leaves that rule out reads it, and it would multiply the states.
      sent: if (keeps(t, AskUntilAnswered)) t.sent else t.sent.union(Set((i, kind(r)))),
      unsent: if (r == Report) t.unsent else t.unsent.exclude(Set(i)) }
    if (r == Report and not(keeps(t, OnlyAnswersSettle)))
      keepSpawn(u, TakenKept, i, { ...t.spawns.get(i), phase: Taken })
    else u
  }

  // Whoever asks after it hasn't got its report, or not any more.
  pure def oweAgain(t: State, i: int): State =
    if (t.spawns.get(i).phase == Taken and keeps(t, OweAgain))
      note(keepSpawn(t, TakenKept, i, { ...t.spawns.get(i), phase: Ended }), i, x => { ...x, settled: false })
    else t
  pure def takeStart(t: State, i: int, v: int): (State, Answer) = {
    val it = t.spawns.get(i)
    if (it.phase == Never) (t, WontRun)
    else if (it.phase != Unknown) (oweAgain(t, i), HaveIt)
    else if (t.target.draining and keeps(t, DrainRefuses)) (refuse(t, i), WontRun)
    else (keepSpawn({ ...t, tookDraining: t.tookDraining or t.target.draining },
      AcceptedKept, i, { ...it, phase: Accepted, input: v }), HaveIt)
  }
  pure def takeCancel(t: State, i: int): (State, Answer) = {
    val it = t.spawns.get(i)
    if (Set(Unknown, Never).contains(it.phase)) (refuse(t, i), WontRun)
    // One that hasn't started yet never does. It ends as every other does, with a report.
    else if (Set(Accepted, Running).contains(it.phase))
      (keepSpawn(t, CancelTakenKept, i, { ...it, cancelled: true }), HaveIt)
    else (oweAgain(t, i), HaveIt)
  }
  // It knows of it, or it never runs it.
  pure def takeKnown(t: State, i: int): (State, Answer) =
    if (Set(Unknown, Never).contains(t.spawns.get(i).phase)) (refuse(t, i), WontRun)
    else (oweAgain(t, i), HaveIt)
  pure def takeReport(t: State, i: int): (State, Answer) = {
    val a = t.asked.get(i)
    val closed = withoutCancel(a)
    if (a.phase == Open)
      (note(end(t, EndKept, i, { ...closed, phase: Reported }), i, x => { ...x, reports: x.reports + 1 }), GotIt)
    // Given up, there already, or forgotten since. The target is done with it all the same.
    else if (a.phase == Gone) (keepAsked(t, EndKept, i, closed), GotIt)
    else (t, GotIt)
  }
  // The other side acts on a request and answers. Checking, writing and answering are one step.
  pure def canTake(t: State, c: Connection): bool = {
    val me = machine(t, other(caller(c.request)))
    me.up and c.answer == NoAnswer and (me.trusts == c.callerKey or not(keeps(t, TrustWhenDone)))
  }
  pure def takeNow(t: State, c: Connection): State = {
    val me = machine(t, other(caller(c.request)))
    val u = { ...t, wronged: t.wronged or me.trusts != c.callerKey }
    val done = match c.request {
      | Start(v) => takeStart(u, c.id, v) | Known => takeKnown(u, c.id) | Cancel => takeCancel(u, c.id) | Report => takeReport(u, c.id)
    }
    { ...done._1, net: t.net.exclude(Set(c)).union(
      if (c.waiting) Set({ ...c, answer: done._2 }) else Set()) }
  }
  pure def canHear(t: State, c: Connection): bool = {
    val me = machine(t, caller(c.request))
    me.up and c.waiting and c.answer != NoAnswer and (me.trusts == c.calleeKey or not(keeps(t, TrustWhenDone)))
  }
  pure def hearNow(t: State, c: Connection): State = {
    val i = c.id
    val a = t.asked.get(i)
    val u = { ...t, net: t.net.exclude(Set(c)),
      wronged: t.wronged or machine(t, caller(c.request)).trusts != c.calleeKey }
    // That a start is accepted doesn't say how the spawn stands, so `Known` may follow. The program leaves it out after
    // the first time that it sends a start: then there is nothing to say yet.
    val heard = if (c.isOld) t.heard else t.heard.union(Set((i, kind(c.request))))
    match c.answer {
      | HaveIt =>
          if (kind(c.request) == CancelKind) {
            note(if (a.phase == Gone) keepAsked(u, EndKept, i, withoutCancel(a))
              else { ...u, heard: heard }, i, x => { ...x, wontStart: true })
          } else if (a.phase == Open and a.cancel == NoCancel) {
            pure def has(it: Asked): Asked = { ...it, there: true }
            { ...u, heard: heard, asked: u.asked.setBy(i, has), askedOnDisk: u.askedOnDisk.setBy(i, has) }
          } else u // too late: the cancel is what counts
      | WontRun => {
          val closed = withoutCancel(a)
          if (a.phase == Open)
            note(end(u, EndKept, i, { ...closed, phase: NeverRan }), i, x =>
              { ...x, wontStart: true, forgotten: x.forgotten or kind(c.request) == KnownKind })
          else if (a.phase == Gone) keepAsked(u, EndKept, i, closed)
          else u
        }
      | GotIt => note(
          if (t.spawns.get(i).phase == Ended) keepSpawn(u, TakenKept, i, { ...t.spawns.get(i), phase: Taken }) else u,
          i, x => { ...x, settled: true })
      | NoAnswer => u
    }
  }
  action send(i: int, r: Request): bool = all { canSend(s, i, r), s' = sendNow(s, i, r) }
  action take(c: Connection): bool = all { s.net.contains(c), canTake(s, c), s' = takeNow(s, c) }
  action hear(c: Connection): bool = all { s.net.contains(c), canHear(s, c), s' = hearNow(s, c) }
  // Before it arrives, or its answer does.
  action lose(c: Connection): bool = all { s.net.contains(c), s' = { ...s, net: s.net.exclude(Set(c)) } }

  // ---- the parent ----

  // A client's request key names the spawn. It counts with the input that came first.
  pure def fits(t: State, i: int, v: int): bool =
    t.asked.get(i).phase == NotAsked or t.asked.get(i).input == v
  action ask(i: int, v: int): bool = all {
    s.parent.up,
    val a = s.asked.get(i)
    if (a.phase == NotAsked) all {
      not(s.seen.get(i).asked), not(s.parent.draining),
      s' = note({ ...keepAsked(s, AskedKept, i, { ...a, phase: Open, input: v }), unsent: s.unsent.union(Set(i)) },
        i, x => { ...x, asked: true, input: v })
    } else all { // again, with another input
      not(fits(s, i, v)), not(keeps(s, OneInputPerKey)),
      s' = keepAsked(s, AskedKept, i, { ...a, input: v })
    }
  }
  action cancel(i: int): bool = all {
    s.parent.up, s.asked.get(i).phase == Open, s.asked.get(i).cancel == NoCancel,
    s' = note(keepAsked(s, CancelKept, i, { ...s.asked.get(i), cancel: CancelOwed }), i, x => { ...x, cancelled: true })
  }
  // Without a connection the call fails at once, but only while the target can't have heard of it.
  action failFast(i: int): bool = all {
    s.parent.up, s.asked.get(i).phase == Open, s.unsent.contains(i) or not(keeps(s, FailOnlyUnsent)),
    s' = note(end(s, EndKept, i, { ...withoutCancel(s.asked.get(i)), phase: NeverRan }), i,
      x => { ...x, wontStart: true })
  }
  // The target couldn't be reached for `timeouts.remote_unreachable_seconds`. Here it may come at any time.
  action tell(i: int): bool = all {
    s.parent.up, s.asked.get(i).phase == Open, not(s.asked.get(i).told),
    s' = note(keepAsked(s, ToldKept, i, { ...s.asked.get(i), told: true }), i, x => { ...x, notices: x.notices + 1 })
  }
  action giveUp(i: int): bool = all {
    s.parent.up, s.asked.get(i).phase == Open,
    val a = s.asked.get(i)
    s' = note(end(s, GiveUpKept, i, { ...a, phase: Gone,
      cancel: if (keeps(s, GiveUpCancels)) CancelOwed else NoCancel }), i, x => { ...x, gaveUp: true, cancelled: true })
  }
  action forgetAsked(i: int): bool = all {
    s.parent.up, not(Set(NotAsked, Open).contains(s.asked.get(i).phase)),
    s' = { ...s, asked: s.asked.set(i, noAsked), askedOnDisk: s.askedOnDisk.set(i, noAsked) }
  }
  action hubSays(word: HubWord): bool = all {
    s.parent.up, s.hub != word,
    s' = if (word == SaysRemoved and not(keeps(s, HubEndsNothing)))
      s.asked.keys().filter(i => s.asked.get(i).phase == Open)
        .fold({ ...s, hub: word }, (t, i) => end(t, EndKept, i, { ...t.asked.get(i), phase: Gone }))
      else { ...s, hub: word }
  }

  // ---- the target ----

  // The process that holds the CLI is made between accepting and starting, so trust is looked at again.
  action start(i: int): bool = all {
    s.target.up, s.spawns.get(i).phase == Accepted, not(s.spawns.get(i).cancelled), s.target.trusts != 0 or not(keeps(s, TrustWhenDone)),
    s' = note({ ...keepSpawn(s, StartedKept, i, { ...s.spawns.get(i), phase: Running }),
        wronged: s.wronged or s.target.trusts == 0 },
      i, x => { ...x, started: x.started + 1, ranWith: s.spawns.get(i).input,
        startedAfterThat: x.startedAfterThat or x.wontStart })
  }
  // It ran to its end, was cancelled or died, or it couldn't be started. The report is saved with it.
  pure def finishNow(t: State, i: int): State =
    { ...t, spawns: t.spawns.setBy(i, x => { ...x, phase: Ended }),
      spawnsOnDisk: t.spawnsOnDisk.set(i, { ...t.spawns.get(i), phase: Ended }) }
  action finish(i: int): bool = all {
    s.target.up, Set(Accepted, Running).contains(s.spawns.get(i).phase), s' = finishNow(s, i)
  }
  action forgetSpawn(i: int): bool = all {
    s.target.up,
    val phase = s.spawns.get(i).phase
    Set(Never, Taken).contains(phase) or (phase == Ended and not(keeps(s, KeepWhatIsOwed))),
    // No request about it is still on its way: it was last asked about longer ago than one may take.
    not(keeps(s, ForgetInQuiet)) or s.net.forall(c => c.id != i or c.answer != NoAnswer),
    not(s.seen.get(i).setBack.contains(Parent)),
    s' = { ...s, spawns: s.spawns.set(i, noSpawn), spawnsOnDisk: s.spawnsOnDisk.set(i, noSpawn) }
  }

  // ---- both ----

  action kill(side: Side): bool = all {
    machine(s, side).up,
    val t = setMachine(s, side, { ...machine(s, side), up: false })
    // What it had been asked goes with it, and so do answers to it. What it asked may still arrive.
    val net = s.net.filter(c => if (c.answer == NoAnswer) caller(c.request) == side else caller(c.request) != side)
      .map(c => if (caller(c.request) == side) { ...c, waiting: false } else c)
    s' = match side {
      | Parent => { ...t, net: net, asked: s.askedOnDisk, unsent: Set(), heard: Set() }
      | Target => { ...t, net: net, spawns: s.spawnsOnDisk }
    }
  }
  action restart(side: Side): bool = all {
    not(machine(s, side).up),
    val t = setMachine(s, side, { ...machine(s, side), up: true })
    // The parent finds the target anew, and then asks again what it had been told.
    s' = if (side == Target) { ...t, heard: Set(), net: t.net.map(c =>
        if (caller(c.request) == Parent and c.answer != NoAnswer) { ...c, isOld: true } else c) }
      else t
  }
  // A backup or a snapshot is put back. Everything that the record can have been before, whether it was or not.
  pure def olderAsked(a: Asked): Set[Asked] = {
    val cancels = if (a.cancel == NoCancel) Set(NoCancel) else Set(NoCancel, CancelOwed)
    Set(noAsked).union(tuples(cancels, Set(false, a.there)).map(((cancel, there)) =>
      { phase: Open, input: a.input, cancel: cancel, told: false, there: there }))
  }
  pure def olderSpawn(it: Spawn, hasRun: bool): Set[Spawn] = {
    val phases = Set(Accepted).union(if (hasRun) Set(Running) else Set())
      .union(if (it.phase == Taken) Set(Ended) else Set())
    Set(noSpawn).union(tuples(phases, Set(false, it.cancelled)).map(((phase, cancelled)) =>
      { ...it, phase: phase, cancelled: cancelled }))
  }
  // What is on its way meanwhile is lost or has come: to the other side it is the same whether that was before or after.
  pure def isQuiet(t: State, i: int): bool = t.net.forall(c => c.id != i)
  action setBackAsked(i: int, a: Asked): bool = all {
    not(s.parent.up), s.returns < s.most.returns, isQuiet(s, i), olderAsked(s.asked.get(i)).contains(a),
    // The target forgets nothing for as long as this may still come, nor after it: it would run the same start again.
    s.spawns.get(i).phase != Unknown or (s.seen.get(i).started == 0 and not(s.seen.get(i).settled)),
    s' = note({ ...s, asked: s.asked.set(i, a), askedOnDisk: s.askedOnDisk.set(i, a), returns: s.returns + 1 },
      i, x => { ...x, ends: 0, reports: 0, notices: 0, cancelled: a.cancel != NoCancel, gaveUp: false,
        wontStart: false, setBack: x.setBack.union(Set(Parent)) })
  }
  action setBackSpawn(i: int, it: Spawn): bool = all {
    not(s.target.up), s.returns < s.most.returns, isQuiet(s, i),
    olderSpawn(s.spawns.get(i), s.seen.get(i).started > 0).contains(it),
    s' = note({ ...s, spawns: s.spawns.set(i, it), spawnsOnDisk: s.spawnsOnDisk.set(i, it), returns: s.returns + 1 },
      i, x => { ...x, started: if (Set(Unknown, Accepted).contains(it.phase)) 0 else x.started,
        settled: false, wontStart: false, setBack: x.setBack.union(Set(Target)) })
  }
  action setBack(i: int): bool = any {
    all { s.asked.get(i).phase != NotAsked, nondet a = olderAsked(s.asked.get(i)).oneOf() setBackAsked(i, a) },
    all { s.spawns.get(i).phase != Unknown,
      nondet it = olderSpawn(s.spawns.get(i), s.seen.get(i).started > 0).oneOf() setBackSpawn(i, it) }
  }
  action trust(side: Side): bool = all {
    machine(s, side).trusts != machine(s, other(side)).key,
    s' = setMachine(s, side, { ...machine(s, side), trusts: machine(s, other(side)).key })
  }
  action distrust(side: Side): bool = all {
    machine(s, side).trusts != 0, s' = setMachine(s, side, { ...machine(s, side), trusts: 0 })
  }
  // `hub revoke` and `hub join`: the machine's ID and journals stay, its key is another.
  action enrollAgain(side: Side): bool = all {
    machine(s, side).key < s.most.keys,
    val t = setMachine(s, side, { ...machine(s, side), key: machine(s, side).key + 1 })
    s' = if (side == Parent and not(keeps(s, RecordsByMachine))) {
        val none = s.spawns.keys().mapBy(_ => noSpawn)
        { ...t, spawns: none, spawnsOnDisk: none }
      } else t
  }
  action drain(side: Side, on: bool): bool = all {
    machine(s, side).up, machine(s, side).draining != on,
    s' = setMachine(s, side, { ...machine(s, side), draining: on })
  }

  pure def nothingYet(ids: Set[int], without: Set[Rule], most: Bounds): State = {
    parent: { up: true, key: 1, trusts: 1, draining: false },
    target: { up: true, key: 1, trusts: 1, draining: false }, hub: SaysThere,
    asked: ids.mapBy(_ => noAsked), askedOnDisk: ids.mapBy(_ => noAsked),
    spawns: ids.mapBy(_ => noSpawn), spawnsOnDisk: ids.mapBy(_ => noSpawn),
    unsent: Set(), heard: Set(), net: Set(), sent: Set(),
    seen: ids.mapBy(_ => nothingSeen), wronged: false, tookDraining: false, returns: 0, without: without, most: most
  }
  action init = s' = nothingYet(Set(1, 2), Set(), { connections: 4, keys: 3, returns: 2 })

  action goesOn(i: int, v: int, side: Side): bool = any {
    ask(i, v), send(i, Start(v)), send(i, Known), send(i, Cancel), send(i, Report), start(i), finish(i),
    all { s.net != Set(), nondet c = s.net.oneOf() any { take(c), hear(c) } },
    restart(side), trust(side), drain(side, false)
  }
  action isDecided(i: int): bool =
    any { cancel(i), failFast(i), tell(i), giveUp(i), forgetAsked(i), forgetSpawn(i) }
  action goesWrong(i: int, side: Side): bool = any {
    setBack(i),
    all { s.net != Set(), nondet c = s.net.oneOf() lose(c) },
    kill(side), distrust(side), enrollAgain(side), drain(side, true),
    { nondet word = Set(SaysThere, SaysAway, SaysRevoked, SaysRemoved).oneOf() hubSays(word) }
  }
  // For the random search. With trouble as likely as the rest, hardly a run would get as far as a report.
  action step = {
    nondet i = s.asked.keys().oneOf()
    nondet v = Set(1, 2).oneOf()
    nondet side = Set(Parent, Target).oneOf()
    nondet rare = 1.to(12).oneOf()
    any { goesOn(i, v, side), all { rare <= 2, isDecided(i) }, all { rare >= 11, goesWrong(i, side) } }
  }
  // For TLC, which visits every state that one spawn can get into. The second is for whoever changes what follows when a
  // machine is set back, as it takes much longer.
  action initSmall = s' = nothingYet(Set(1), Set(), { connections: 2, keys: 2, returns: 0 })
  action initSetBack = s' = nothingYet(Set(1), Set(), { connections: 2, keys: 2, returns: 1 })
  action stepSmall = {
    nondet side = Set(Parent, Target).oneOf()
    any { goesOn(1, 1, side), isDecided(1), goesWrong(1, side) }
  }

  // ---- what must hold ----

  def each(holds: (Asked, Spawn, Seen) => bool): bool =
    s.asked.keys().forall(i => holds(s.asked.get(i), s.spawns.get(i), s.seen.get(i)))

  val startsOnce = each((a, it, x) => x.started <= 1)
  val runsWhatWasAsked = each((a, it, x) => x.started > 0 implies x.ranWith == x.input)
  // Cancelled, refused, unknown or never sent.
  val neverRanIsFinal = each((a, it, x) => not(x.startedAfterThat))
  val endsOnce = each((a, it, x) => x.ends <= 1 and x.reports <= x.ends)
  // The target is done with a report only once the parent has it, or its owner has given up. A parent that was set back
  // has to ask for it, which `nobodyWaitsForEver` looks at.
  val noReportLost = each((a, it, x) =>
    (it.phase == Taken or (it.phase == Unknown and x.started > 0))
      implies (x.setBack.contains(Parent) or (a.phase != Open and (x.reports == 1 or x.gaveUp))))
  val settledStaysSettled = each((a, it, x) => x.settled implies it.phase != Ended)
  val nothingRunsUnknown = each((a, it, x) => (a.phase == NotAsked and owes(it.phase)) implies (x.ends > 0 or x.setBack.contains(Parent)))
  val toldOnce = each((a, it, x) => x.notices <= 1)
  val onlyTrusted = not(s.wronged)
  val drainTakesNothing = not(s.tookDraining)
  val drainedOwesNothing = and {
    drained(s, Target) implies each((a, it, x) =>
      not(owes(it.phase)) or (it.phase == Ended and s.target.trusts == 0)),
    drained(s, Parent) implies each((a, it, x) => a.phase != Open)
  }
  // That the target doesn't know what it had accepted.
  val onlyAnOlderCopyForgets = each((a, it, x) => x.forgotten implies x.setBack != Set())
  val onlyTheOwnerGivesUp = each((a, it, x) => a.phase == Gone implies x.gaveUp)

  // Both run, trust each other's keys, and nothing is lost any more: only what is due is sent, once.
  pure def exchange(t: State, i: int, r: Request): State =
    if (not(canSend(t, i, r))) t
    else {
      val asked = sendNow(t, i, r)
      val taken = takeNow(asked, asked.net.getOnlyElement())
      hearNow(taken, taken.net.getOnlyElement())
    }
  pure def talk(t: State): State = t.asked.keys().fold(t, (u, i) => {
    val known = exchange(exchange(u, i, Start(u.asked.get(i).input)), i, Known)
    val told = exchange(known, i, Cancel)
    val it = told.spawns.get(i)
    exchange(if (owes(it.phase) and it.phase != Ended and it.cancelled) finishNow(told, i) else told, i, Report)
  })
  pure def together(t: State): State = {
    ...t, net: Set(), parent: { ...t.parent, up: true, trusts: t.target.key },
    target: { ...t.target, up: true, trusts: t.parent.key }, heard: if (t.target.up) t.heard else Set()
  }
  pure def runOut(t: State): State = t.asked.keys().fold(t, (u, i) =>
    if (Set(Accepted, Running).contains(u.spawns.get(i).phase)) finishNow(u, i) else u)
  // From every state: what was cancelled ends by itself, and once the rest has too, nobody waits. What is over for the
  // parent it cancels no more, so a target that is set back may run that to its end again.
  val nobodyWaitsForEver = {
    val talked = talk(together(s))
    val over = talk(runOut(talked))
    s.asked.keys().forall(i => and {
      (s.seen.get(i).cancelled and s.asked.get(i).phase != NotAsked) implies and {
        talked.asked.get(i).phase != Open,
        not(owes(talked.spawns.get(i).phase)) or (s.asked.get(i).phase != Open and s.seen.get(i).setBack.contains(Target))
      },
      over.asked.get(i).phase != Open, over.asked.get(i).cancel != CancelOwed,
      not(owes(over.spawns.get(i).phase))
    })
  }

  val safety = and {
    startsOnce, runsWhatWasAsked, neverRanIsFinal, endsOnce, noReportLost, settledStaysSettled,
    nothingRunsUnknown, toldOnce, onlyTrusted, drainTakesNothing, drainedOwesNothing,
    onlyAnOlderCopyForgets, onlyTheOwnerGivesUp, nobodyWaitsForEver
  }
}
