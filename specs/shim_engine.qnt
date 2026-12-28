// Engine reducer shared by the shim and the daemon's log projection. The
// shim's stdin write is deliberately NOT a log event or part of this reducer.
module shim_engine {
  // Reports name whose they are, and which of them the parent may have had before.
  type Purpose = Request | Note | Check | Reports({ of: Set[int], again: Set[int] })
  type Message = { purpose: Purpose, mayJoin: bool }
  type Command = Start | Give(Message) | Answer | Interrupt(int) | Close
  type Status = Waiting | Sending | Started | Ended | Failed | Unknown | Withdrawn
  type Outcome = Completed | Cancelled | ProcessExited
  type Event =
    | Taken(int)
    | Applied(int)
    | MessageSending(int)
    | MessageRefused(int)
    | MessageFailed(int)
    | MessageUnknown(int)
    | MessageWithdrawn(int)
    | MessageSaved(int) // the CLI has it in its own conversation for good
    | ExecutionStarted(int)
    | ExecutionJoined(int)
    | ExecutionEnded(Outcome)
    | Stream
    | PermissionOpened
    | PermissionClosed
    | Background(bool)
    | CheckWork
    | Unfamiliar // from a newer build: every reader skips it
    | Exited

  // An execution may carry a message that isn't saved yet. If it is cut off then, nobody can tell whether the
  // CLI has the message.
  type Mail = { message: Message, status: Status, saved: bool, interrupted: bool, answered: bool }
  type Engine = {
    mail: int -> Mail, active: bool, members: Set[int],
    // The CLI started the execution, though a message may have joined it since. In a conversation shared with a
    // person's TUI it is the person's: the core never interrupts it, nor opens what it asks for
    // (`EngineCore::is_the_persons`). This model has no shared conversations yet: Step 5b of the Rust rewrite
    // adds them.
    beganAlone: bool,
    interrupting: bool, permission: bool, background: bool, checkWorked: bool,
    closing: bool, exited: bool
  }
  pure val emptyEngine: Engine = {
    mail: Map(), active: false, members: Set(), beganAlone: false,
    interrupting: false, permission: false, background: false, checkWorked: false,
    closing: false, exited: false
  }
  pure def ordinary(p: Purpose): Message = { purpose: p, mayJoin: true }
  pure def isSettled(x: Status): bool = Set(Ended, Failed, Unknown, Withdrawn).contains(x)
  pure def withStatus(e: Engine, id: int, x: Status): Engine =
    { ...e, mail: e.mail.set(id, { ...e.mail.get(id), status: x }) }
  pure def canOffer(e: Engine, id: int): bool = all {
    not(e.closing), not(e.interrupting),
    e.mail.keys().forall(k => e.mail.get(k).status != Sending),
    e.mail.get(id).status == Waiting,
    not(e.active) or e.mail.get(id).message.mayJoin
  }

  pure def interrupt(e: Engine, id: int): Engine =
    if (id == -1)
      { ...e, interrupting: e.interrupting or e.beganAlone }
    else if (not(e.mail.keys().contains(id))) e
    else {
      val m = e.mail.get(id)
      match m.status {
        | Waiting => { ...e, mail: e.mail.set(id, { ...m, status: Withdrawn, interrupted: true }) }
        | Sending => { ...e, mail: e.mail.set(id, { ...m, interrupted: true }) }
        | Started => { ...e, interrupting: true }
        | _ => e
      }
    }

  pure def apply(e: Engine, commands: List[Command], event: Event): Engine =
    match event {
      | Applied(id) => match commands[id] {
        | Give(m) => { ...e, checkWorked: if (m.purpose == Check) false else e.checkWorked, mail: e.mail.put(id, {
            message: m, status: Waiting, saved: false, interrupted: false, answered: false
          }) }
        | Interrupt(target) => interrupt(e, target)
        | Close => { ...e, closing: true }
        | _ => e
      }
      | MessageSending(id) => withStatus(e, id, Sending)
      | MessageRefused(id) => withStatus(e, id, if (e.mail.get(id).interrupted) Withdrawn else Waiting)
      | MessageFailed(id) => withStatus(e, id, Failed)
      | MessageUnknown(id) => withStatus(e, id, Unknown)
      | MessageWithdrawn(id) => withStatus(e, id, Withdrawn)
      | MessageSaved(id) => { ...e, mail: e.mail.set(id, { ...e.mail.get(id), saved: true }) }
      | ExecutionStarted(id) => if (id == -1)
          { ...e, active: true, members: Set(), beganAlone: true }
        else {
          val m = e.mail.get(id)
          { ...withStatus(e, id, Started), active: true, members: Set(id),
            interrupting: m.interrupted }
        }
      | ExecutionJoined(id) =>
        { ...withStatus(e, id, Started), members: e.members.union(Set(id)),
          interrupting: e.interrupting or e.mail.get(id).interrupted }
      | ExecutionEnded(outcome) => {
        val mail = e.members.fold(e.mail, (m, id) =>
          {
            // Only a CLI that has the message can complete or cancel what it carries it in.
            val saved = m.get(id).saved or outcome != ProcessExited
            m.set(id, { ...m.get(id), status: if (saved) Ended else Unknown, saved: saved,
              answered: outcome == Completed, interrupted: outcome == Cancelled })
          })
        { ...e, mail: mail, active: false, members: Set(), beganAlone: false,
          interrupting: false, permission: false }
      }
      | PermissionOpened => { ...e, permission: true }
      | PermissionClosed => { ...e, permission: false }
      | Background(on) => { ...e, background: on }
      | CheckWork => { ...e, checkWorked: true }
      | Exited => { ...e, exited: true }
      | _ => e
    }
}
