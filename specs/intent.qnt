// One client key K. The log bits belong to K's original run and survive a resume.
// A complete frame and an append are different events, as are an append and stdin.
module intent_model {
  const FENCE: str
  var s: {
    daemon: str, restarts: int, holder: bool, harness: bool, runNumber: int,
    writer: str, frame: str, maySend: bool, calls: int, intentRun: int,
    status: str, inputLogged: bool, ackLogged: bool, ack: str,
    receipts: int, executions: int, seenUuid: bool, recovered: bool,
    reply: str, holderDeaths: int
  }

  action init = s' = {
    daemon: "ready", restarts: 0, holder: true, harness: true, runNumber: 1,
    writer: "open", frame: "idle", maySend: false, calls: 0, intentRun: 0,
    status: "absent", inputLogged: false, ackLogged: false, ack: "none",
    receipts: 0, executions: 0, seenUuid: false, recovered: false,
    reply: "absent", holderDeaths: 0
  }
  val serving = Set("ready", "upgrading").contains(s.daemon)
  val finalStatus = Set("accepted", "notSent", "unknown").contains(s.status)
  // Each invocation loses its reply and may retry. Only insertion authorizes a send.
  action threadPrompt = all {
    s.daemon == "ready", s.calls < 3,
    if (s.status == "absent") all {
      s.holder, s.harness, s.writer == "open",
      s' = { ...s, calls: s.calls + 1, intentRun: s.runNumber, status: "journaled",
        maySend: true, reply: "journaled", recovered: false }
    } else s' = { ...s, calls: s.calls + 1, reply: s.status }
  }
  action startFrame = all {
    serving, s.maySend, s.intentRun == s.runNumber, s.holder, s.writer == "open", s.frame == "idle",
    s' = { ...s, maySend: false, frame: "partial" }
  }
  action finishFrame = all {
    serving, s.writer == "open", s.frame == "partial", s' = { ...s, frame: "complete" }
  }
  action acceptFrame = all {
    s.holder, s.frame == "complete", s' = { ...s, frame: "accepted" }
  }
  action appendInput = all {
    s.holder, Set("accepted", "tornInput").contains(s.frame),
    nondet complete = Set(false, true).oneOf()
    s' = { ...s, frame: if (complete) "logged" else "tornInput",
      inputLogged: s.inputLogged or complete }
  }
  action writeStdin = all {
    s.holder, s.frame == "logged", s.harness,
    // Claude deduplicates K within this process. Count wire receipts before that filter.
    s' = { ...s, frame: "idle", receipts: s.receipts + 1, seenUuid: true,
      executions: if (s.seenUuid) s.executions else s.executions + 1,
      ack: if (s.seenUuid) s.ack else "pending" }
  }
  action stdinClosed = all {
    s.holder, s.frame == "logged", not(s.harness), s' = { ...s, frame: "idle" }
  }
  action emitQueued = all {
    s.harness, s.holder, s.ack == "pending", s' = { ...s, ack: "emitted" }
  }
  action appendQueued = all {
    s.holder, s.ack == "emitted", s' = { ...s, ack: "none", ackLogged: true }
  }
  action followLog = all {
    serving, not(finalStatus), s.inputLogged,
    s' = { ...s, status: if (s.ackLogged) "accepted" else "sent" }
  }

  action daemonDies = all {
    s.daemon != "down", s' = { ...s, daemon: "down", maySend: false,
      writer: if (s.writer == "open") "old" else s.writer }
  }
  action restartDaemon = all {
    s.daemon == "down", s.restarts < 2,
    s' = { ...s, restarts: s.restarts + 1, daemon: "recover" }
  }
  action holderDies = all {
    s.holder, s' = { ...s, holder: false, holderDeaths: s.holderDeaths + 1,
      frame: "idle", ack: "none", writer: "closed" }
  }
  action harnessDies = all {
    s.harness, s' = { ...s, harness: false, ack: if (s.ack == "pending") "none" else s.ack }
  }
  // The exit record is last: EOF and buffered queued output are reconciled before close.
  action holderFinishes = all {
    s.holder, not(s.harness), s.ack == "none", s.frame == "idle",
    s' = { ...s, holder: false, writer: "closed" }
  }
  action connectionFailed = all {
    serving, not(s.holder and s.intentRun == s.runNumber), not(finalStatus), s.status != "absent",
    s' = { ...s, daemon: "recover", maySend: false,
      writer: if (s.writer == "open") "old" else s.writer }
  }

  action discardPartialAtEof = all {
    s.holder, s.writer == "old", s.frame == "partial", s' = { ...s, frame: "idle" }
  }
  action drainOldWriter = all {
    s.holder, s.writer == "old",
    any {
      Set("idle", "logged").contains(s.frame),
      FENCE == "socketEOF" and Set("accepted", "tornInput").contains(s.frame)
    },
    s' = { ...s, writer: "closed" }
  }
  action reconnect = all {
    s.daemon == "recover", s.holder, s.writer == "closed", s' = { ...s, writer: "open" }
  }
  // Recovery reads after reconnect or proof the old holder is dead. The two alternative
  // fence settings exercise the ambiguous read order and a worker logging after EOF.
  action readRunLog = all {
    s.daemon == "recover", FENCE == "earlyRead" or not(s.holder) or s.writer == "open",
    val outcome =
      if (finalStatus or s.status == "absent") s.status
      else if (s.ackLogged) "accepted"
      else if (not(s.inputLogged)) "notSent"
      else if (s.holder and s.intentRun == s.runNumber) "sent"
      else "unknown"
    s' = { ...s, daemon: "ready", status: outcome, recovered: s.status != "absent" }
  }
  action beginUpgrade = all { s.daemon == "ready", s' = { ...s, daemon: "upgrading" } }
  action finishUpgrade = all {
    s.daemon == "upgrading", s.status == "absent" or finalStatus,
    s' = { ...s, daemon: "down", maySend: false,
      writer: if (s.writer == "open") "old" else s.writer }
  }
  // Another explicit launch request may resume the thread even before K is reconciled.
  // A new process starts with an empty UUID cache. It cannot consume its predecessor's fd.
  action resumeHarness = all {
    s.daemon == "ready", s.runNumber == 1, not(s.holder), not(s.harness), not(s.maySend),
    s' = { ...s, runNumber: 2, holder: true, harness: true, writer: "open", seenUuid: false, reply: "absent" }
  }
  // A failed append neither authorizes a send nor exposes a complete line.
  action diskFull = all {
    any { serving, s.daemon == "recover", s.holder and s.ack == "emitted",
      Set("accepted", "tornInput").contains(s.frame) }, s' = s
  }
  action step = any {
    threadPrompt, startFrame, finishFrame, acceptFrame, appendInput, writeStdin,
    stdinClosed, emitQueued, appendQueued, followLog, daemonDies, restartDaemon, holderDies,
    harnessDies, holderFinishes, connectionFailed, discardPartialAtEof, drainOldWriter, reconnect,
    readRunLog, beginUpgrade, finishUpgrade, resumeHarness, diskFull, s' = s
  }

  val atMostOnce = s.receipts <= 1 and s.executions <= 1
  val notSentFinal = s.status == "notSent" implies s.receipts == 0
  val acceptedWasReceived = s.status == "accepted" implies (s.ackLogged and s.receipts == 1)
  val statusHasEvidence = all {
    s.status == "sent" implies s.inputLogged,
    s.status == "unknown" implies (s.inputLogged and not(s.ackLogged) and not(s.maySend)),
    s.recovered implies Set("sent", "accepted", "notSent", "unknown").contains(s.status),
    s.receipts > 0 implies s.inputLogged,
    Set("notSent", "unknown", "accepted").contains(s.reply) implies s.reply == s.status
  }
  val intentSafety = atMostOnce and notSentFinal and acceptedWasReceived and statusHasEvidence
  val retriedAcrossResume = s.calls == 3 and s.runNumber == 2 and s.restarts == 2
    and s.intentRun == 1 and s.holderDeaths > 0 and s.receipts == 1 and s.reply == "accepted"
}
module intent { import intent_model(FENCE = "loggedBeforeReconnect").* }
module intent_early_read { import intent_model(FENCE = "earlyRead").* }
module intent_socket_eof { import intent_model(FENCE = "socketEOF").* }
