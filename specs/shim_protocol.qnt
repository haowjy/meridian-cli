// One root thread with a child and grandchild, plus one possible later attempt
// on the child thread. Only root mail is expanded; descendant CLI lifetimes are real.
// The root may have a second child, the neighbour, of which there is only whether its report is ready.
module shim_protocol {
  import shim_engine.* from "./shim_engine"
  import shim_delivery.* from "./shim_delivery"

  type Daemon = Ready | Down | Recovering
  type Phase = Absent | Journaled | Spawned | Locked | Dead | Abandoned | Closed
  type Record = NoRecord | Published | Claimed
  type Assignment = NoAssignment | Open | Ok | AssignmentFailed | AssignmentCancelled
  type Mode = Codex | Claude | InProcess
  type Attempt = {
    phase: Phase, mode: Mode, authorized: bool, connected: bool,
    record: Record, cli: bool, ran: bool, cleaned: bool,
    commands: List[Command], wire: List[int], pending: int, taken: Set[int],
    sentToCli: Set[int], offered: int, steer: bool, written: bool,
    log: List[Event], engine: Engine, view: Engine, cursor: int, startLine: int,
    answers: int -> Set[int], // durable text blocks keyed by execution start
    committed: Set[int], expired: bool,
    assignment: Assignment, cancelledByCascade: bool, done: bool, rearm: bool, checked: Set[int], needsCheck: bool
  }
  pure def emptyAttempt(mode: Mode): Attempt = {
    phase: Absent, mode: mode, authorized: false, connected: false,
    record: NoRecord, cli: false, ran: false, cleaned: false,
    commands: [], wire: [], pending: -1, taken: Set(),
    sentToCli: Set(), offered: -1, steer: false, written: false,
    log: [], engine: emptyEngine, view: emptyEngine, cursor: 0, startLine: -1,
    answers: Map(), committed: Set(), expired: false,
    assignment: NoAssignment, cancelledByCascade: false, done: false, rearm: false, checked: Set(), needsCheck: false
  }
  type State = {
    daemon: Daemon, attempts: int -> Attempt, covered: Set[int],
    cancelComplete: bool, debts: Debts, neighbour: Neighbour, early: Set[int], wait: Wait
  }
  type Neighbour = NoNeighbour | Works | Finished
  var s: State
  pure val CHILD = 2 // its first attempt, whose assignment the debt is for
  pure val NEIGHBOUR = 5
  pure val noDebts: Debts = Set(CHILD, NEIGHBOUR).mapBy(_ => noDebt)
  pure val ids = Set(1, 2, 3, 4)
  def at(i: int): Attempt = s.attempts.get(i)
  def updateAttempt(i: int, a: Attempt): State = { ...s, attempts: s.attempts.set(i, a) }
  pure def vacant(a: Attempt): bool = Set(Absent, Abandoned, Closed).contains(a.phase)
  pure def hasClose(a: Attempt): bool = a.commands.length() > 0 and a.commands[a.commands.length() - 1] == Close
  pure def recordEvent(a: Attempt, e: Event): Attempt =
    { ...a, log: a.log.append(e), engine: apply(a.engine, a.commands, e) }
  pure def command(a: Attempt, c: Command): Attempt = { ...a, commands: a.commands.append(c) }
  pure def fullyRead(a: Attempt): bool = a.cursor == a.log.length()
  pure def gone(a: Attempt): bool = a.phase == Abandoned or a.cleaned or a.view.exited
  pure def ended(p: Assignment): bool = Set(Ok, AssignmentFailed, AssignmentCancelled).contains(p)
  def reportReady(i: int): bool = {
    val a = at(i)
    ended(a.assignment) and (not(a.cancelledByCascade) or (vacant(a) and gone(a) and fullyRead(a)))
  }
  def isReady(d: int): bool = if (d == NEIGHBOUR) s.neighbour == Finished else reportReady(d)
  val readyDebts = s.debts.keys().filter(isReady)
  def holds(i: int): bool = i == 1 and s.debts.those(keepsOpen) != Set()
  def grant(i: int): bool = s.daemon == Ready and not(s.covered.contains(i))
  pure def alive(a: Attempt): bool = a.phase == Locked and not(a.engine.exited)

  action initAs(mode: Mode, check: bool): bool =
    s' = {
      daemon: Ready, attempts: ids.mapBy(i =>
        { ...emptyAttempt(mode), needsCheck: i == 1 and check }),
      covered: Set(), cancelComplete: false, debts: noDebts, neighbour: NoNeighbour,
      early: Set(), wait: noWait
    }
  action init = {
    nondet mode = Set(Codex, Claude, InProcess).oneOf()
    nondet check = Set(true, false).oneOf()
    initAs(mode, check)
  }
  pure def owes(d: Debt): Debt = { ...d, owed: true }
  action journal(i: int, asks: bool): bool = all {
    grant(i), at(i).phase == Absent,
    if (i == 4) gone(at(2)) and vacant(at(2))
    else if (i > 1) grant(i - 1) and at(i - 1).assignment == Open and at(i - 1).cli and not(at(i - 1).done)
    else true,
    {
      val b = { ...at(i), phase: Journaled, assignment: Open }
      val c = command(command(b, Start), Give(ordinary(if (asks) Request else Note)))
      s' = { ...updateAttempt(i, c), debts: if (i == CHILD and asks) s.debts.change(Set(CHILD), owes) else s.debts }
    }
  }
  action askNeighbour = all {
    grant(1), at(1).assignment == Open, at(1).cli, s.neighbour == NoNeighbour,
    s' = { ...s, neighbour: Works, debts: s.debts.change(Set(NEIGHBOUR), owes) }
  }
  action neighbourEnds = all {
    s.daemon == Ready, s.neighbour == Works,
    s' = { ...s, neighbour: Finished }
  }
  action spawn(i: int): bool = all {
    grant(i), at(i).phase == Journaled,
    s' = updateAttempt(i, { ...at(i), phase: Spawned })
  }
  action lockLog(i: int): bool = all {
    at(i).phase == Spawned, s' = updateAttempt(i, { ...at(i), phase: Locked })
  }
  action connect(i: int): bool = all {
    s.daemon == Ready, alive(at(i)), not(at(i).connected),
    s' = updateAttempt(i, { ...at(i), connected: true })
  }
  action disconnect(i: int): bool = all {
    at(i).connected,
    // Socket ingress and taking a command are different. Even a replaced
    // connection may have handed complete frames to the shim.
    s' = updateAttempt(i, { ...at(i), connected: false })
  }
  action authorize(i: int): bool = all {
    grant(i), at(i).connected, not(at(i).authorized),
    val a = at(i)
    all {
      val b = if (a.commands.length() == 0) command(a, Start) else a
      s' = updateAttempt(i, { ...b, authorized: true })
    }
  }
  pure def abandon(a: Attempt, outcome: Assignment): Attempt =
    { ...a, phase: Abandoned, connected: false, record: Claimed, assignment: outcome }
  action startTimeout(i: int): bool = all {
    s.daemon == Ready, not(at(i).connected), not(at(i).authorized), not(vacant(at(i))),
    s' = updateAttempt(i, abandon(at(i), AssignmentFailed))
  }
  pure def scheduleClose(a: Attempt): Attempt = if (hasClose(a)) a else command(a, Close)
  pure def cancel(a: Attempt): Attempt =
    if (vacant(a)) a
    else {
      val b = if (a.assignment == Open) { ...a, assignment: AssignmentCancelled, cancelledByCascade: true } else a
      if (a.authorized) scheduleClose(b) else abandon(b, AssignmentCancelled)
    }
  action cascade(root: int): bool = all {
    s.daemon == Ready, at(root).phase != Absent, s.covered == Set(),
    val covers = ids.filter(i => i >= root and (root != 3 or i == 3)
      and at(i).phase != Absent)
    all {
      s' = { ...s, covered: covers,
        attempts: s.attempts.keys().mapBy(i => if (covers.contains(i)) cancel(at(i)) else at(i)) }
    }
  }
  action finishCancel = all {
    s.daemon == Ready, s.covered != Set(), not(s.cancelComplete),
    s.covered.forall(i => gone(at(i))),
    s' = { ...s, cancelComplete: true }
  }

  action enqueue(i: int, c: Command): bool = all {
    grant(i), at(i).authorized, at(i).assignment == Open, not(hasClose(at(i))),
    at(i).commands.length() < 9, match c {
      | Give(m) => Set(Request, Note).contains(m.purpose)
      | Answer => true | Interrupt(_) => true | _ => false
    },
    s' = updateAttempt(i, command(at(i), c))
  }
  pure def observedTaken(a: Attempt, n: int): bool =
    a.log.slice(0, a.cursor).indices().exists(k => a.log[k] == Taken(n))
  def canSend(i: int, n: int): bool = {
    val a = at(i)
    s.daemon == Ready and a.authorized and a.connected and n >= 0 and n < a.commands.length()
    and not(observedTaken(a, n)) and not(a.wire.indices().exists(k => a.wire[k] == n))
    and (grant(i) or a.commands[n] == Close)
    and a.commands.indices().forall(k => k >= n or observedTaken(a, k)
      or a.wire.indices().exists(j => a.wire[j] == k) or not(grant(i)))
  }
  pure def reportsIn(c: Command): Set[int] = match c {
    | Give(m) => match m.purpose { | Reports(r) => r.of | _ => Set() }
    | _ => Set()
  }
  pure def isReport(c: Command): bool = reportsIn(c) != Set()
  action send(i: int, n: int): bool = all {
    canSend(i, n),
    s' = updateAttempt(i, { ...at(i), wire: at(i).wire.append(n) })
  }
  // A sent frame can be lost without a take. Later bytes from that connection
  // cannot overtake it. A reconnect consults the durable log, not this queue.
  action loseWire(i: int): bool = all {
    not(at(i).connected), at(i).wire.length() > 0,
    s' = updateAttempt(i, { ...at(i), wire: [] })
  }
  action take(i: int): bool = all {
    alive(at(i)), at(i).pending == -1, at(i).wire.length() > 0,
    val a = at(i)
    all {
      val n = a.wire[0]
      all {
        val b = { ...a, wire: a.wire.slice(1, a.wire.length()) }
        all {
          s' = updateAttempt(i, if (a.taken.contains(n)) b
            else recordEvent({ ...b, pending: n, taken: b.taken.union(Set(n)) }, Taken(n)))
        }
      }
    }
  }
  action act(i: int): bool = all {
    alive(at(i)), at(i).pending >= 0,
    val a = at(i)
    all {
      val n = a.pending
      all {
        val c = a.commands[n]
        all {
          // Applied is a projection of command-specific effects, not a sixth command
          // or proposed wire/log tag. For Start, publish and release are separate.
          val b = recordEvent({ ...a, pending: -1 }, Applied(n))
          all {
            val e = if (c == Answer and b.engine.permission) recordEvent(b, PermissionClosed) else b
            all {
              s' = updateAttempt(i, if (c == Start and a.mode != InProcess) { ...e, record: Published }
                else if (c == Start) { ...e, cli: true, ran: true } else e)
            }
          }
        }
      }
    }
  }
  action releaseCli(i: int): bool = all {
    alive(at(i)), at(i).record == Published, not(at(i).ran), not(at(i).engine.closing),
    s' = updateAttempt(i, { ...at(i), cli: true, ran: true })
  }

  // Any delay before it stands for a CLI that isn't ready, such as one that still opens its conversation.
  action offer(i: int, m: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.cli, a.engine.mail.keys().contains(m), canOffer(a.engine, m),
      // FIFO among eligible messages; a joinable message can pass an
      // earlier non-joinable one while an execution is running.
      a.engine.mail.keys().forall(k => k >= m or not(canOffer(a.engine, k))),
      not(a.sentToCli.contains(m)),
      s' = updateAttempt(i, recordEvent({ ...a, offered: m, written: false,
        steer: a.mode == Codex and a.engine.active }, MessageSending(m)))
    }
  }
  action writeCli(i: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.cli, a.offered >= 0, not(a.written), not(a.engine.closing),
      s' = updateAttempt(i, { ...a, written: true, sentToCli: a.sentToCli.union(Set(a.offered)) })
    }
  }
  action refuse(i: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.written, a.steer,
      // Proof of refusal permits a retry; an accepted but unobserved steer
      // instead becomes unknown when its target execution ends.
      s' = updateAttempt(i, recordEvent({ ...a, offered: -1, written: false, steer: false,
        sentToCli: a.sentToCli.exclude(Set(a.offered)) }, MessageRefused(a.offered)))
    }
  }
  action failedWrite(i: int, ambiguous: bool): bool = all {
    val a = at(i)
    all {
      alive(a), a.written, a.offered >= 0,
      s' = updateAttempt(i, recordEvent({ ...a, offered: -1, written: false, steer: false },
        if (ambiguous) MessageUnknown(a.offered) else MessageFailed(a.offered)))
    }
  }
  // The CLI can't take a message any more, or never could, so one that waits fails without being offered.
  action neverOffered(i: int, m: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.cli, a.engine.mail.keys().contains(m), a.engine.mail.get(m).status == Waiting,
      s' = updateAttempt(i, recordEvent(a, MessageFailed(m)))
    }
  }
  action member(i: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.cli, a.written, not(a.engine.closing),
      not(a.engine.active) or a.engine.mail.get(a.offered).message.mayJoin,
      val e = if (a.engine.active) ExecutionJoined(a.offered) else ExecutionStarted(a.offered)
      s' = updateAttempt(i, recordEvent({ ...a, offered: -1, written: false, steer: false }, e))
    }
  }
  // Some time after the execution took it up: the CLI calls the model first, or writes just after it says so.
  action saves(i: int): bool = all {
    val a = at(i)
    val unsaved = a.engine.members.filter(k => not(a.engine.mail.get(k).saved))
    all {
      alive(a), a.cli, unsaved != Set(), a.log.length() < 45,
      nondet k = unsaved.oneOf()
      s' = updateAttempt(i, recordEvent(a, MessageSaved(k)))
    }
  }
  action autonomous(i: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.cli, not(a.engine.active), not(a.engine.closing), a.offered == -1,
      s' = updateAttempt(i, recordEvent(a, ExecutionStarted(-1)))
    }
  }
  action executionEnd(i: int, outcome: Outcome): bool = all {
    val a = at(i)
    all {
      alive(a), a.engine.active, not(a.engine.permission) or outcome != Completed,
      // It may complete although it is to be interrupted. The core keeps an interrupt while the adapter is behind
      // (`Readiness::Behind`), and the execution may be over by then or before the interrupt arrives.
      outcome != Cancelled or a.engine.interrupting or a.engine.closing,
      val b = if (a.steer)
        recordEvent({ ...a, offered: -1, written: false, steer: false }, MessageUnknown(a.offered))
        else a
      all {
        s' = updateAttempt(i, recordEvent(b, ExecutionEnded(outcome)))
      }
    }
  }
  action output(i: int, event: Event): bool = all {
    val a = at(i)
    all {
      alive(a), a.engine.active, a.log.length() < 45,
      match event {
        | PermissionOpened => not(a.engine.permission)
        | CheckWork => a.checked != Set()
        | Stream => true
        | _ => false
      },
      s' = updateAttempt(i, recordEvent(a, event))
    }
  }
  action background(i: int, on: bool): bool = all {
    val a = at(i)
    all {
      alive(a), a.cli, a.engine.background != on,
      s' = updateAttempt(i, recordEvent(a, Background(on)))
    }
  }
  action futureEvent(i: int): bool = all {
    // From a shim newer than the daemon, after going back to an older Meridian.
    alive(at(i)), at(i).log.length() < 45,
    s' = updateAttempt(i, recordEvent(at(i), Unfamiliar))
  }

  pure def finishMail(a: Attempt): Attempt = {
    val b = if (a.offered >= 0)
      recordEvent({ ...a, offered: -1, written: false, steer: false }, MessageUnknown(a.offered))
      else a
    val c = if (b.engine.active) recordEvent(b, ExecutionEnded(ProcessExited)) else b
    c.engine.mail.keys().fold(c, (x, k) =>
      if (x.engine.mail.get(k).status == Waiting) recordEvent(x, MessageWithdrawn(k)) else x)
  }
  action exit(i: int): bool = all {
    val a = at(i)
    all {
      alive(a), a.authorized, a.engine.closing or a.cli,
      s' = updateAttempt(i, recordEvent({ ...finishMail(a), cli: false, connected: false, phase: Dead }, Exited))
    }
  }
  action shimDies(i: int): bool = all {
    val a = at(i)
    all {
      Set(Spawned, Locked).contains(a.phase),
      s' = updateAttempt(i, { ...a, phase: Dead, connected: false, wire: [], pending: -1 })
    }
  }
  action closeDeadline(i: int): bool = all {
    s.daemon == Ready, alive(at(i)), hasClose(at(i)) or at(i).commands.indices().exists(k =>
      not(at(i).taken.contains(k)) and (match at(i).commands[k] { | Interrupt(_) => true | _ => false })),
    // Abstract expiration of the Interrupt/Close take deadline or Close exit deadline.
    shimDies(i)
  }
  action daemonDies = all {
    s.daemon != Down,
    s' = { ...s, daemon: Down, wait: { ...s.wait, live: false },
      attempts: ids.mapBy(i => { ...at(i), connected: false }) }
  }
  action restart = all { s.daemon == Down, s' = { ...s, daemon: Recovering } }
  action recovered = all {
    s.daemon == Recovering,
    ids.forall(i => at(i).expired or fullyRead(at(i))),
    // Covered IDs were appended atomically and restored before Ready.
    s' = { ...s, daemon: Ready }
  }

  pure def endEvent(e: Event): bool = match e { | ExecutionEnded(_) => true | _ => false }
  pure def startEvent(e: Event): bool = match e { | ExecutionStarted(_) => true | _ => false }
  pure def memberId(e: Event): int = match e {
    | ExecutionStarted(k) => k | ExecutionJoined(k) => k | _ => -1
  }
  pure def answerFrom(a: Attempt, first: int, limit: int): Set[int] =
    a.log.indices().filter(k => k > first and k < limit and a.log[k] == Stream)
  pure def unfinishedText(a: Attempt): Set[int] =
    if (a.startLine < 0) Set() else answerFrom(a, a.startLine, a.cursor)
  action saveAnswer(i: int): bool = all {
    val a = at(i)
    all {
      s.daemon != Down, not(a.expired), a.startLine >= 0, not(a.answers.keys().contains(a.startLine)),
      if (fullyRead(a)) a.phase == Dead and a.cleaned else endEvent(a.log[a.cursor]),
      s' = updateAttempt(i, { ...a, answers: a.answers.put(a.startLine, answerFrom(a, a.startLine, a.cursor)) })
    }
  }
  // What the parent's journal says of one of its commands. Not that it arrived when an execution takes it up: that may
  // be cut off before the CLI has saved it.
  pure def fate(a: Attempt, k: int): Fate =
    if (not(a.view.mail.keys().contains(k))) (if (a.phase == Closed) NotArrived else NotKnown)
    else {
      val m = a.view.mail.get(k)
      if (m.saved) Arrived
        else if (m.status == Unknown) Lost
        else if (Set(Failed, Withdrawn).contains(m.status)) NotArrived
        else NotKnown
    }
  // The state once this is what the daemon knows of the attempt.
  def learn(i: int, b: Attempt): State = {
    val a = at(i)
    val news = if (i != 1) Set() else b.commands.indices().filter(k =>
      isReport(b.commands[k]) and fate(b, k) != fate(a, k))
    { ...updateAttempt(i, b), debts: news.fold(s.debts, (ds, k) =>
      ds.settle(reportsIn(b.commands[k]), fate(b, k))) }
  }
  action read(i: int): bool = all {
    val a = at(i)
    all {
      s.daemon != Down, not(a.expired), not(fullyRead(a)),
      val e = a.log[a.cursor]
      all {
        not(endEvent(e)) or a.answers.keys().contains(a.startLine),
        val b = {
          ...a, view: apply(a.view, a.commands, e), cursor: a.cursor + 1,
          startLine: if (startEvent(e)) a.cursor else if (endEvent(e)) -1 else a.startLine,
          committed: if (endEvent(e)) a.committed.union(Set(a.startLine)) else a.committed
        }
        s' = { ...learn(i, b), early: if (i == 1 and e == ExecutionEnded(Completed)) readyDebts else s.early }
      }
    }
  }
  action cleanup(i: int): bool = all {
    val a = at(i)
    all {
      s.daemon != Down, a.phase == Dead, not(a.cleaned), fullyRead(a),
      s' = updateAttempt(i, { ...a, record: if (a.record == NoRecord) Claimed else a.record,
        cleaned: true, cli: false })
    }
  }

  pure def settled(a: Attempt): bool =
    a.commands.indices().forall(k => match a.commands[k] {
      | Give(_) => a.view.mail.keys().contains(k) and isSettled(a.view.mail.get(k).status)
      | _ => true
    }) and not(a.view.active)
  pure def answered(a: Attempt): bool =
    a.commands.indices().forall(k => match a.commands[k] {
      | Give(m) => m.purpose != Request or (a.view.mail.keys().contains(k) and a.view.mail.get(k).answered)
      | _ => true
    })
  pure def interruptedRequests(a: Attempt): Set[int] =
    a.view.mail.keys().filter(k => {
      val m = a.view.mail.get(k)
      m.message.purpose == Request and m.interrupted and m.status != Unknown
    })
  def noHolds(i: int): bool = {
    val a = at(i)
    (a.done or not(a.view.background)) and not(a.rearm) and not(holds(i))
  }
  // What ends an assignment that still waits: an interrupt, a request that went wrong, or a CLI that refuses reports,
  // which would be given them again and again.
  pure def problems(a: Attempt): Set[int] = a.view.mail.keys().filter(k => {
    val m = a.view.mail.get(k)
    val counts = match m.message.purpose { | Request => true | Reports(_) => m.saved or m.status == Failed | _ => false }
    counts and isSettled(m.status) and not(m.answered) and not(m.interrupted)
  })
  pure def endsEarly(a: Attempt): bool = a.view.mail.keys().exists(k => {
    val m = a.view.mail.get(k)
    m.interrupted and m.status != Unknown
  }) or problems(a) != Set()
  def mayEnd(i: int): bool = {
    val a = at(i)
    a.assignment == Open and fullyRead(a) and settled(a)
      and (noHolds(i) or endsEarly(a))
  }
  // After `done` too: the latest counts. That its agent is asked again turns it off.
  action setRearm(i: int, on: bool): bool = all {
    grant(i), at(i).assignment == Open, at(i).rearm != on,
    s' = updateAttempt(i, { ...at(i), rearm: on })
  }
  action done = all {
    grant(1), at(1).assignment == Open, not(at(1).done), s.covered == Set(),
    val kids = Set(2, 3, 4).filter(i => at(i).phase != Absent and not(vacant(at(i))))
    all {
      s' = { ...s, covered: kids,
        // What it asks for from now on holds it again.
        debts: s.debts.change(s.debts.those(keepsOpen), d => { ...d, delivery: Waived }),
        attempts: ids.mapBy(i => if (i == 1) { ...at(i), done: true, rearm: false }
          else if (kids.contains(i)) cancel(at(i)) else at(i)) }
    }
  }
  pure def pendingChecks(a: Attempt): Set[int] =
    if (not(a.needsCheck) or a.done) Set()
    else a.commands.indices().filter(k => match a.commands[k] {
      | Give(m) => m.purpose == Request and not(a.checked.contains(k))
      | _ => false
    })
  action closingCheck(i: int): bool = all {
    grant(i), mayEnd(i), at(i).cli, interruptedRequests(at(i)) == Set(),
    val a = at(i)
    val pending = pendingChecks(a)
    all {
      pending != Set(),
      val k = pending.fold(a.commands.length(), (n, j) => if (j < n) j else n)
      s' = updateAttempt(i, { ...command(a, Give(ordinary(Check))), checked: a.checked.union(Set(k)) })
    }
  }
  action finishAssignment(i: int): bool = all {
    grant(i), mayEnd(i),
    val a = at(i)
    all {
      pendingChecks(a) == Set() or interruptedRequests(a) != Set(),
      not(gone(a)), a.cli,
      val outcome = if (interruptedRequests(a) != Set()) AssignmentCancelled
        else if (answered(a) and problems(a) == Set()) Ok else AssignmentFailed
      s' = updateAttempt(i, scheduleClose({ ...a, assignment: outcome }))
    }
  }
  pure def closingOnly(a: Attempt): bool = a.checked != Set() and pendingChecks(a) == Set() and not(a.view.checkWorked) and a.commands.indices().forall(k => match a.commands[k] {
      | Give(m) => m.purpose == Check or (a.view.mail.keys().contains(k) and isSettled(a.view.mail.get(k).status))
      | _ => true
    })
  action finishDead(i: int): bool = all {
    val a = at(i)
    all {
      s.daemon != Down, a.phase == Dead, a.cleaned, fullyRead(a),
      a.startLine < 0 or a.answers.keys().contains(a.startLine),
      val b = if (a.startLine < 0) a else {
        ...a, committed: a.committed.union(Set(a.startLine)), startLine: -1,
        view: apply(a.view, a.commands, ExecutionEnded(ProcessExited))
      }
      all {
        val c = { ...b, phase: Closed,
          assignment: if (a.assignment != Open) a.assignment
            else if (interruptedRequests(a) != Set() and mayEnd(i)) AssignmentCancelled
            else if (answered(a) and noHolds(i) and (closingOnly(a)
              or (settled(a) and pendingChecks(a) == Set()))) Ok else AssignmentFailed }
        val recoveredView = c.view.mail.keys().fold(c.view, (e, k) =>
          match e.mail.get(k).status {
            | Waiting => withStatus(e, k, Withdrawn)
            | Sending => withStatus(e, k, Unknown)
            | _ => e
          })
        s' = learn(i, { ...c, view: recoveredView })
      }
    }
  }
  action expireLog(i: int): bool = all {
    val a = at(i)
    all {
      s.daemon == Ready, a.phase == Closed, not(a.expired), a.startLine < 0,
      a.log.indices().forall(k => not(startEvent(a.log[k])) or a.committed.contains(k)),
      s' = updateAttempt(i, { ...a, expired: true })
    }
  }

  // Its last execution completed: anything else has ended its assignment.
  val idle = all {
    grant(1), at(1).assignment == Open, at(1).cli, fullyRead(at(1)), settled(at(1)),
    not(endsEarly(at(1)))
  }
  val isWaitedFor = s.wait.live and s.wait.takes and s.wait.of.exists(d => s.debts.get(d).free())
  val dueNow = if (idle and not(isWaitedFor)) due(s.debts, readyDebts, s.early) else Set()
  action giveReports = all {
    dueNow != Set(), at(1).commands.length() < 9,
    // The intent and its numbered command are one journal append.
    val again = dueNow.filter(d => mayHaveArrived(s.debts.get(d)))
    val a = command(at(1), Give({ purpose: Reports({ of: dueNow, again: again }), mayJoin: false }))
    s' = { ...updateAttempt(1, a), debts: s.debts.reserve(dueNow, Reserved) }
  }

  // Whoever isn't owed them, or waits for what the child does later, takes nothing.
  action openWait(which: Set[int], takes: bool): bool = all {
    s.daemon == Ready, not(s.wait.live), s.debts.those(d => d.delivery == Given) == Set(),
    which.forall(d => if (d == NEIGHBOUR) s.neighbour != NoNeighbour else at(d).phase != Absent),
    not(takes) or which.subseteq(s.debts.keys()),
    s' = { ...s, wait: { ...noWait, of: which, takes: takes, live: true, confirmed: s.wait.confirmed } }
  }
  // Journaled before it is sent. What is on its way already is only named.
  action answerWait = all {
    s.daemon == Ready, s.wait.live, not(s.wait.answered), s.wait.of.forall(isReady),
    val given = if (s.wait.takes) s.wait.of.filter(d => s.debts.get(d).free()) else Set()
    s' = { ...s, debts: s.debts.reserve(given, Given),
      wait: { ...s.wait, answered: true, given: given } }
  }
  // The client has printed it.
  action confirmWait = all {
    s.daemon == Ready, s.wait.live, s.wait.answered,
    s' = { ...s, debts: s.debts.settle(s.wait.given, Arrived),
      wait: { ...s.wait, live: false, confirmed: s.wait.confirmed.union(s.wait.given) } }
  }
  // Its time is over, or its connection.
  action leaveWait = all { s.wait.live, s' = { ...s, wait: { ...s.wait, live: false } } }
  action countLostWait = all {
    s.daemon == Ready, not(s.wait.live), s.debts.those(d => d.delivery == Given) != Set(),
    s' = { ...s, debts: s.debts.settle(s.wait.given, Lost) }
  }
  action retryWait = all {
    s.daemon == Ready, not(s.wait.live), s.wait.given != Set(),
    s' = { ...s, wait: { ...s.wait, live: true } }
  }

  action lifecycle(i: int): bool = any {
    journal(i, true), journal(i, false), spawn(i), lockLog(i), connect(i), authorize(i),
    startTimeout(i), releaseCli(i), exit(i), cleanup(i), finishDead(i), expireLog(i)
  }
  action transport(i: int): bool = any {
    disconnect(i), loseWire(i), take(i), act(i), read(i), saveAnswer(i),
    { nondet n = at(i).commands.indices().oneOf(); send(i, n) }
  }
  action engineStep(i: int): bool = any {
    { nondet m = at(i).engine.mail.keys().oneOf(); offer(i, m) },
    { nondet m = at(i).engine.mail.keys().oneOf(); neverOffered(i, m) },
    writeCli(i), refuse(i), failedWrite(i, false), failedWrite(i, true), member(i), saves(i), autonomous(i),
    { nondet o = Set(Completed, Cancelled, ProcessExited).oneOf(); executionEnd(i, o) },
    { nondet e = Set(Stream, PermissionOpened, CheckWork).oneOf(); output(i, e) },
    { nondet on = Set(true, false).oneOf(); background(i, on) }
  }
  action hostStep(i: int): bool = any {
    enqueue(i, Give(ordinary(Request))), enqueue(i, Give(ordinary(Note))),
    enqueue(i, Give({ purpose: Request, mayJoin: false })),
    enqueue(i, Answer),
    { nondet k = at(i).commands.indices().union(Set(-1)).oneOf(); enqueue(i, Interrupt(k)) },
    closingCheck(i), finishAssignment(i),
    { nondet on = Set(true, false).oneOf(); setRearm(i, on) }
  }
  action faults(i: int): bool = any {
    daemonDies, restart, recovered, shimDies(i), closeDeadline(i), cascade(i), finishCancel,
    futureEvent(i)
  }
  action deliveryStep = any {
    giveReports, askNeighbour, neighbourEnds,
    { nondet which = Set(Set(CHILD), Set(NEIGHBOUR), Set(CHILD, NEIGHBOUR), Set(4)).oneOf()
      nondet takes = Set(true, false).oneOf()
      openWait(which, takes) },
    answerWait, confirmWait, leaveWait, countLostWait, retryWait
  }
  action step = any {
    { nondet i = ids.oneOf(); lifecycle(i) },
    { nondet i = ids.oneOf(); transport(i) },
    { nondet i = ids.oneOf(); engineStep(i) },
    { nondet i = ids.oneOf(); hostStep(i) },
    { nondet i = ids.oneOf(); faults(i) },
    deliveryStep, done, s' = s
  }

  // These prefixes are also reached by openA and debtReady in the scenario
  // module. Seeding there gives the random search 40 steps *after* launch.
  pure def readyRoot(mode: Mode, busy: bool): Attempt = {
    val cs = [Start, Give(ordinary(Request))]
    val begin = [Taken(0), Applied(0), Taken(1), Applied(1), MessageSending(1), ExecutionStarted(1)]
    val ls = if (busy) begin else begin.append(ExecutionEnded(Completed))
    val e = ls.foldl(emptyEngine, (v, event) => apply(v, cs, event))
    { ...emptyAttempt(mode), phase: Locked, assignment: Open, authorized: true,
      connected: true, record: Published, cli: true, ran: true, commands: cs,
      taken: Set(0, 1), sentToCli: Set(1), log: ls, engine: e, view: e, cursor: ls.length(),
      startLine: if (busy) 5 else -1, committed: if (busy) Set() else Set(5),
      answers: if (busy) Map() else Map(5 -> Set())
    }
  }
  action initRunning = {
    nondet mode = Set(Codex, Claude).oneOf()
    s' = { daemon: Ready, covered: Set(), cancelComplete: false, debts: noDebts, neighbour: NoNeighbour,
      early: Set(), wait: noWait,
      attempts: ids.mapBy(i => if (i == 1) readyRoot(mode, true) else emptyAttempt(mode)) }
  }
  action initOwed = {
    nondet retry = Set(true, false).oneOf()
    nondet neighbour = Set(NoNeighbour, Works, Finished).oneOf()
    val child = command(command(emptyAttempt(Claude), Start), Give(ordinary(Request)))
    val root = readyRoot(Claude, false)
    val rs = [Taken(2), Applied(2), MessageSending(2), MessageUnknown(2)]
    val rc = root.commands.append(Give({ purpose: Reports({ of: Set(CHILD), again: Set() }), mayJoin: false }))
    val rewound = {
      ...root, commands: rc, taken: Set(0, 1, 2), sentToCli: Set(1, 2),
      cursor: root.cursor + rs.length(), log: root.log.concat(rs),
      engine: rs.foldl(root.engine, (e, l) => apply(e, rc, l)),
      view: rs.foldl(root.view, (e, l) => apply(e, rc, l))
    }
    val first = noDebts.change(Set(CHILD), owes)
    val second = if (retry) first.reserve(Set(CHILD), Reserved).settle(Set(CHILD), Lost) else first
    s' = { daemon: Ready, covered: Set(), cancelComplete: false, neighbour: neighbour, early: Set(), wait: noWait,
      debts: if (neighbour == NoNeighbour) second else second.change(Set(NEIGHBOUR), owes),
      attempts: ids.mapBy(i => if (i == 1) (if (retry) rewound else root)
        else if (i == 2) abandon(child, AssignmentFailed) else emptyAttempt(Claude)) }
  }
  action runningStep = any {
    lifecycle(1), transport(1), engineStep(1), hostStep(1), faults(1),
    { nondet i = Set(2, 3, 4).oneOf(); lifecycle(i) },
    { nondet i = Set(2, 3, 4).oneOf(); transport(i) },
    { nondet i = Set(2, 3, 4).oneOf(); faults(i) },
    deliveryStep, done, s' = s
  }
  action owedStep = any {
    deliveryStep, transport(1), engineStep(1), shimDies(1), cleanup(1), finishDead(1), finishAssignment(1),
    daemonDies, restart, recovered, connect(1), done, s' = s
  }
  action launchOnlyStep = any {
    journal(1, true), spawn(1), lockLog(1), connect(1), authorize(1), startTimeout(1),
    cascade(1), finishCancel, send(1, 0), take(1), act(1), releaseCli(1), s' = s
  }
  val observedCancel = s.cancelComplete
  val observedSteerLoss = at(1).view.mail.keys().exists(k => at(1).view.mail.get(k).status == Unknown)
  val observedRestartWithText = s.daemon == Recovering and unfinishedText(at(1)) != Set()
  val observedConfirmed = s.wait.confirmed != Set()
  val observedBatch = at(1).commands.indices().exists(k => reportsIn(at(1).commands[k]).size() == 2)
  val observedMixed = Set(Consumed, UnknownOnce) == s.debts.keys().map(d => s.debts.get(d).delivery)
  val observedUncertain = s.debts.those(d => d.delivery == Uncertain) != Set()

  val launchAndCancel = ids.forall(i => {
    val a = at(i)
    (a.ran implies (a.authorized and (a.record == Published or a.mode == InProcess)))
      and (a.record == Claimed implies (not(a.ran) or a.mode == InProcess))
      and (gone(a) implies not(a.cli))
      and (s.covered.contains(i) and a.authorized and not(vacant(a)) implies hasClose(a))
  }) and (s.cancelComplete implies s.covered.forall(i => gone(at(i))))
  val orderedCommands = ids.forall(i => {
    val a = at(i)
    val l = a.log.indices().filter(k => match a.log[k] { | Taken(_) => true | _ => false })
    val pairs = l.map(k => match a.log[k] { | Taken(n) => (k, n) | _ => (-1, -1) })
    pairs.forall(p => pairs.forall(q => p._1 < q._1 implies p._2 < q._2))
      and (a.pending >= 0 implies a.taken.contains(a.pending))
  })
  val engineSafety = ids.forall(i => {
    val a = at(i)
    val sending = a.engine.mail.keys().filter(k => a.engine.mail.get(k).status == Sending)
    sending.size() <= 1 and (a.offered >= 0 implies sending == Set(a.offered))
      and (not(a.engine.active) implies a.engine.members == Set())
      and (a.engine.interrupting implies a.engine.active)
      and a.engine.members.forall(k => a.engine.mail.get(k).status == Started)
      and a.engine.mail.keys().forall(k => a.engine.mail.get(k).status == Ended implies a.engine.mail.get(k).saved)
      and a.log.indices().forall(k => match a.log[k] {
        | ExecutionJoined(m) => a.engine.mail.get(m).message.mayJoin
        | _ => true
      })
  })
  val assignmentSafety = ids.forall(i => {
    val a = at(i)
    (a.assignment == Ok implies answered(a))
      and a.checked.size() == a.commands.indices().filter(k => a.commands[k] == Give(ordinary(Check))).size()
  })
  val logSafety = ids.forall(i => {
    val a = at(i)
    a.cursor <= a.log.length()
      and (a.expired implies (a.startLine < 0 and a.log.indices().forall(k =>
        not(startEvent(a.log[k])) or a.committed.contains(k))))
      and a.committed.forall(k => a.answers.keys().contains(k))
      and (a.view.active implies a.startLine >= 0)
      and a.answers.keys().forall(k => startEvent(a.log[k]) and a.answers.get(k) ==
        answerFrom(a, k, a.log.indices().filter(j => j > k and endEvent(a.log[j]))
          .fold(a.log.length(), (n, j) => if (n < j) n else j)))
  })
  val reportIsolation = at(1).log.indices().forall(k => match at(1).log[k] {
    | ExecutionJoined(m) => not(isReport(at(1).commands[m]))
    | _ => true
  })
  val noUnsafeMailboxRetry = ids.forall(i => {
    val a = at(i)
    a.sentToCli.forall(k => a.engine.mail.get(k).status != Waiting)
      and a.view.mail.keys().forall(k => a.view.mail.get(k).status != Unknown or
        a.phase == Closed or a.engine.mail.get(k).status == Unknown)
  })
  val deliverySafety = {
    val a = at(1)
    val carrying = a.commands.indices().filter(k => isReport(a.commands[k]))
    s.debts.keys().forall(d => {
      val debt = s.debts.get(d)
      val mine = carrying.filter(k => reportsIn(a.commands[k]).contains(d))
      // Those that may have reached it, or still may.
      val may = mine.filter(k => fate(a, k) != NotArrived)
      all {
        debt.delivery != NotSent implies debt.owed,
        // Never lost: it counts as arrived only when the CLI has it or a client printed it.
        debt.delivery == Consumed implies (s.wait.confirmed.contains(d)
          or mine.exists(k => a.engine.mail.keys().contains(k) and a.engine.mail.get(k).saved)),
        // Never sent more than twice, and then the second says so.
        may.size() <= 2,
        may.forall(k => may.forall(j => j < k implies (match a.commands[k] {
          | Give(m) => match m.purpose { | Reports(r) => r.again.contains(d) | _ => false }
          | _ => false
        }))),
        // What nobody will send holds nobody: once it is ready it is on its way, or can still be sent.
        keepsOpen(debt) implies (open(debt) or debt.sent < 2)
      }
    })
  }
  // Nobody is told that all went well while a report is still to come.
  val holdSafety = at(1).assignment == Ok implies (s.debts.those(keepsOpen) == Set() or endsEarly(at(1)))
  val safety = holdSafety and launchAndCancel and orderedCommands and engineSafety and assignmentSafety and logSafety and deliverySafety and reportIsolation and noUnsafeMailboxRetry
}
