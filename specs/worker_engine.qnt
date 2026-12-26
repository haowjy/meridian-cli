// Engine reducer shared by the worker and the daemon's log projection. The
// worker's stdin write is deliberately NOT a log event or part of this reducer.
module worker_engine {
  type Purpose = Request | Note | Check | Report(int)
  type Message = { purpose: Purpose, mayJoin: bool }
  type Command = Start | Give(Message) | Answer | Stop(int) | Close
  type Status = Waiting | Sending | Started | Ended | Failed | Unknown | Withdrawn
  type Outcome = Completed | Cancelled | Interrupted
  type Event =
    | Taken(int)
    | Applied(int)
    | MessageSending(int)
    | MessageRefused(int)
    | MessageFailed(int)
    | MessageUnknown(int)
    | MessageWithdrawn(int)
    | TurnStarted(int)
    | TurnJoined(int)
    | TurnEnded(Outcome)
    | Stream
    | PermissionOpened
    | PermissionClosed
    | NativeWork(bool)
    | CheckWork
    | Unfamiliar // from a newer build: every reader skips it
    | Exited

  type Mail = { message: Message, status: Status, stopped: bool, answered: bool }
  type Engine = {
    mail: int -> Mail, active: bool, members: Set[int],
    beganAlone: bool, // the CLI started the turn, though a message may have joined it since
    stopping: bool, permission: bool, nativeWork: bool, checkWorked: bool,
    closing: bool, exited: bool
  }
  pure val emptyEngine: Engine = {
    mail: Map(), active: false, members: Set(), beganAlone: false,
    stopping: false, permission: false, nativeWork: false, checkWorked: false,
    closing: false, exited: false
  }
  pure def ordinary(p: Purpose): Message = { purpose: p, mayJoin: true }
  pure def isSettled(x: Status): bool = Set(Ended, Failed, Unknown, Withdrawn).contains(x)
  pure def withStatus(e: Engine, id: int, x: Status): Engine =
    { ...e, mail: e.mail.set(id, { ...e.mail.get(id), status: x }) }
  pure def canOffer(e: Engine, id: int): bool = all {
    not(e.closing), not(e.stopping),
    e.mail.keys().forall(k => e.mail.get(k).status != Sending),
    e.mail.get(id).status == Waiting,
    not(e.active) or e.mail.get(id).message.mayJoin
  }

  pure def stop(e: Engine, id: int): Engine =
    if (id == -1)
      { ...e, stopping: e.stopping or e.beganAlone }
    else if (not(e.mail.keys().contains(id))) e
    else {
      val m = e.mail.get(id)
      match m.status {
        | Waiting => { ...e, mail: e.mail.set(id, { ...m, status: Withdrawn, stopped: true }) }
        | Sending => { ...e, mail: e.mail.set(id, { ...m, stopped: true }) }
        | Started => { ...e, stopping: true }
        | _ => e
      }
    }

  pure def apply(e: Engine, commands: List[Command], event: Event): Engine =
    match event {
      | Applied(id) => match commands[id] {
        | Give(m) => { ...e, checkWorked: if (m.purpose == Check) false else e.checkWorked, mail: e.mail.put(id, {
            message: m, status: Waiting, stopped: false, answered: false
          }) }
        | Stop(target) => stop(e, target)
        | Close => { ...e, closing: true }
        | _ => e
      }
      | MessageSending(id) => withStatus(e, id, Sending)
      | MessageRefused(id) => withStatus(e, id, if (e.mail.get(id).stopped) Withdrawn else Waiting)
      | MessageFailed(id) => withStatus(e, id, Failed)
      | MessageUnknown(id) => withStatus(e, id, Unknown)
      | MessageWithdrawn(id) => withStatus(e, id, Withdrawn)
      | TurnStarted(id) => if (id == -1)
          { ...e, active: true, members: Set(), beganAlone: true }
        else {
          val m = e.mail.get(id)
          { ...withStatus(e, id, Started), active: true, members: Set(id),
            stopping: m.stopped }
        }
      | TurnJoined(id) =>
        { ...withStatus(e, id, Started), members: e.members.union(Set(id)),
          stopping: e.stopping or e.mail.get(id).stopped }
      | TurnEnded(outcome) => {
        val mail = e.members.fold(e.mail, (m, id) =>
          m.set(id, { ...m.get(id), status: Ended, answered: outcome == Completed, stopped: outcome == Cancelled }))
        { ...e, mail: mail, active: false, members: Set(), beganAlone: false,
          stopping: false, permission: false }
      }
      | PermissionOpened => { ...e, permission: true }
      | PermissionClosed => { ...e, permission: false }
      | NativeWork(on) => { ...e, nativeWork: on }
      | CheckWork => { ...e, checkWorked: true }
      | Exited => { ...e, exited: true }
      | _ => e
    }
}
