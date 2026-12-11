// One headless run, one representative named PID/group leader, two daemon restarts.
// Process death preserves completed appends. Only a complete newline is evidence.
module holder {
  var s: {
    daemon: str, restarts: int, daemonFd: bool, holderFd: bool, logExists: bool,
    holder: str, harness: str, journal: str, firstLine: str, exitLine: str,
    ran: bool, exited: bool, exitBeforeHolderDeath: bool, signalledOther: bool, cancel: str, requested: bool
  }

  action init = s' = {
    daemon: "launch", restarts: 0, daemonFd: false, holderFd: false, logExists: false,
    holder: "absent", harness: "absent", journal: "empty", firstLine: "absent",
    exitLine: "absent", ran: false, exited: false, exitBeforeHolderDeath: false, signalledOther: false,
    cancel: "none", requested: false
  }

  val locked = s.daemonFd or s.holderFd
  val socketAnswers = s.holder == "listening" and s.holderFd
  val childAlive = Set("held", "running").contains(s.harness)
  val canStart = s.daemon == "launch" and s.journal == "started"

  action appendRunStart = all {
    s.daemon == "launch", s.journal == "empty", s' = { ...s, journal: "started" }
  }
  action createAndLockLog = all {
    canStart, not(s.logExists), s' = { ...s, logExists: true, daemonFd: true }
  }
  action startHolder = all {
    canStart, s.daemonFd, s.holder == "absent",
    s' = { ...s, daemon: "awaitAnswer", holder: "inherited", holderFd: true }
  }
  action makeSessionGroupAndSubreaper = all {
    s.holder == "inherited", s' = { ...s, holder: "isolated" }
  }
  action openSocket = all { s.holder == "isolated", s' = { ...s, holder: "listening" } }
  action holderAnswers = all {
    Set("awaitAnswer", "recover").contains(s.daemon), socketAnswers, s.journal == "started",
    s' = { ...s, daemon: "connected", daemonFd: false }
  }
  action forkHeld = all {
    socketAnswers, s.harness == "absent", s.cancel != "stopped",
    s' = { ...s, harness: "held" }
  }
  action writeFirstLine = all {
    socketAnswers, s.harness != "absent", s.firstLine != "complete",
    nondet written = Set("torn", "complete").oneOf()
    s' = { ...s, firstLine: written }
  }
  action letHarnessExec = all {
    socketAnswers, s.harness == "held", s.firstLine == "complete",
    s' = { ...s, harness: "running", ran: true }
  }
  action requestCancel = all {
    s.daemon != "down", s.journal == "started", not(s.ran), not(s.requested),
    s' = { ...s, cancel: "pending", requested: true }
  }
  // No durable pending-cancel rule is specified. After delivery the holder owns stop.
  action deliverCancel = all {
    s.daemon == "connected", socketAnswers, s.cancel == "pending", s.harness == "running",
    s' = { ...s, cancel: "stopped",
      harness: if (childAlive) "exited" else s.harness, exited: s.exited or childAlive }
  }

  action harnessExits = all {
    childAlive, s' = { ...s, harness: "exited", exited: true,
      exitBeforeHolderDeath: s.holderFd and s.ran }
  }
  action reusePid = all {
    s.harness == "exited", s' = { ...s, harness: "anotherBirth" }
  }
  action appendExitLine = all {
    socketAnswers, s.exited, s.firstLine == "complete", s.exitLine != "complete",
    nondet written = Set("torn", "complete").oneOf()
    s' = { ...s, exitLine: written }
  }
  action syncLog = all {
    socketAnswers, s.exitLine == "complete", s' = { ...s, holder: "synced" }
  }
  action releaseLock = all {
    s.holder == "synced", s' = { ...s, holderFd: false, holder: "unlocked" }
  }
  action holderExits = all { s.holder == "unlocked", s' = { ...s, holder: "dead" } }

  action holderDies = all {
    not(Set("absent", "dead").contains(s.holder)),
    // The pre-exec gate fails closed. After exec EOF can take time to end a harness.
    s' = { ...s, holder: "dead", holderFd: false,
      harness: if (s.harness == "held") "exited" else s.harness,
      exited: s.exited or s.harness == "held" }
  }
  action daemonDies = all {
    s.daemon != "down",
    s' = { ...s, daemon: "down", daemonFd: false,
      cancel: if (s.cancel == "pending") "none" else s.cancel }
  }
  action restartDaemon = all {
    s.daemon == "down", s.restarts < 2,
    s' = { ...s, daemon: "recover", restarts: s.restarts + 1 }
  }
  action lostConnection = all {
    s.daemon == "connected", not(socketAnswers), s' = { ...s, daemon: "recover" }
  }
  action waitForSocket = all {
    Set("recover", "awaitAnswer").contains(s.daemon), locked, not(socketAnswers), s' = s
  }
  val finalRead = all {
    s.daemon == "recover", s.journal == "started", not(locked)
  }
  action recordExit = all {
    finalRead, s.exitLine == "complete", s' = { ...s, journal: "exited" }
  }
  // An absent log is an empty sweep. Once free after hand-off the log cannot grow.
  action verifyBirth = all {
    finalRead, s.exitLine != "complete",
    s' = { ...s, daemon: if (s.firstLine == "complete" and childAlive) "verified" else "swept" }
  }
  // The documented birth-time check and numeric signal are separate operations.
  action signalVerifiedPid = all {
    s.daemon == "verified", s' = { ...s, daemon: "swept",
      signalledOther: s.signalledOther or s.harness == "anotherBirth",
      harness: if (childAlive) "exited" else s.harness, exited: s.exited or childAlive }
  }
  action recordCrash = all {
    s.daemon == "swept", s' = { ...s, journal: "crashed", daemon: "recover" }
  }
  // A zero-byte failed write retries in place. Short first and exit writes are explicit.
  action diskFull = all {
    any { s.daemon == "launch", s.daemon == "swept", finalRead, socketAnswers,
      s.holder == "synced" }, s' = s
  }

  action step = any {
    appendRunStart, createAndLockLog, startHolder, makeSessionGroupAndSubreaper,
    openSocket, holderAnswers, forkHeld, writeFirstLine, letHarnessExec, requestCancel,
    deliverCancel, harnessExits, reusePid, appendExitLine, syncLog, releaseLock,
    holderExits, holderDies, daemonDies, restartDaemon, lostConnection, waitForSocket,
    recordExit, verifyBirth, signalVerifiedPid, recordCrash, diskFull, s' = s
  }

  val noLiveCrash = s.journal == "crashed" implies not(childAlive or s.holderFd)
  val everyExecNamed = s.ran implies s.firstLine == "complete"
  val recordedExitSurvives = s.exitLine == "complete" implies s.journal != "crashed"
  val cancelledStartRecorded = (s.requested and s.harness == "running") implies
    (s.firstLine == "complete" and s.journal == "started")
  val holderSafety = noLiveCrash and everyExecNamed and recordedExitSurvives and cancelledStartRecorded

  val exitStatusSurvives = (s.exitBeforeHolderDeath and s.journal == "crashed") implies
    s.exitLine == "complete"
  val sweepOnlyNamedBirth = not(s.signalledOther)
  val waitingHasResponder = (s.daemon == "awaitAnswer" and s.daemonFd) implies s.holder != "dead"
  val cancelSurvivesRestart = (s.requested and s.harness == "running") implies s.cancel != "none"
}
