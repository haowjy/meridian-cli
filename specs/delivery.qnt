module delivery_model {
  const STDIO: bool
  const WAIT_RECORD: str
  const RETRY_UNKNOWN: bool

  type Delivery = {
    daemon: str,
    diskFull: bool,
    childHarnessAlive: bool,
    childHolderAlive: bool,
    childPromptEnded: bool,
    reportPublished: bool,
    deliveryScheduled: bool,
    parent: str,
    parentRun: int,
    parentHolderAlive: bool,
    cold: bool,
    needsPersonTurn: bool,
    intent: str,
    attempt: int,
    intentRun: int,
    intentJournaledAfterWait: bool,
    turnStarted: bool,
    turnStartEvidence: str,
    waitOpen: bool,
    waitReturned: bool,
    waitReceiptPending: bool,
    waitConsumed: bool,
    daemonDiedAfterWait: bool,
    automaticStarts: int,
    automaticStartAfterWait: bool,
  }

  var s: Delivery

  // The child already owes this parent one report, as recorded in its prompt line.
  action init = s' = {
    daemon: "running",
    diskFull: false,
    childHarnessAlive: true,
    childHolderAlive: true,
    childPromptEnded: false,
    reportPublished: false,
    deliveryScheduled: false,
    parent: "working",
    parentRun: 1,
    parentHolderAlive: true,
    cold: false,
    needsPersonTurn: false,
    intent: "absent",
    attempt: 0,
    intentRun: 0,
    intentJournaledAfterWait: false,
    turnStarted: false,
    turnStartEvidence: "none",
    waitOpen: false,
    waitReturned: false,
    waitReceiptPending: false,
    waitConsumed: false,
    daemonDiedAfterWait: false,
    automaticStarts: 0,
    automaticStartAfterWait: false,
  }

  val running = s.daemon == "running"
  val consumed = s.intent == "consumed" or s.waitConsumed
  val sent = s.intent == "sent" or s.intent == "accepted"
  val intentRunIsLive = s.parent != "dormant" and s.intentRun == s.parentRun
  val intentRunIsClosed =
    s.intentRun != s.parentRun or (s.parent == "dormant" and not(s.parentHolderAlive))
  val canDeliverToParent = s.parent == "idle" and not(s.needsPersonTurn)
  val canJournalIntent =
    s.intent == "absent" or s.intent == "not_sent" or (RETRY_UNKNOWN and s.intent == "unknown")
  val reservedByWait = s.waitOpen or s.waitReceiptPending

  action childHarnessDies = all {
    s.childHarnessAlive,
    s' = { ...s, childHarnessAlive: false },
  }

  action childHolderDies = all {
    s.childHolderAlive,
    s' = { ...s, childHolderAlive: false },
  }

  action endChildPrompt = all {
    running,
    not(s.diskFull),
    not(s.childPromptEnded),
    s' = { ...s, childPromptEnded: true },
  }

  // The report can be reconstructed after a crash between the outcome and its rename.
  action publishReport = all {
    running,
    not(s.diskFull),
    s.childPromptEnded,
    not(s.reportPublished),
    s' = { ...s, reportPublished: true, deliveryScheduled: true },
  }

  action parentTurnEndsNormally = all {
    s.parent == "working",
    s' = { ...s, parent: "idle", cold: false, needsPersonTurn: false },
  }

  action parentGoesCold = all {
    s.parent == "idle",
    not(s.cold),
    s' = { ...s, cold: true },
  }

  // A holder crash collapses the sweep into becoming dormant.
  action parentHolderDies = all {
    s.parentHolderAlive,
    s' = { ...s, parent: "dormant", parentHolderAlive: false, cold: true },
  }

  action parentHarnessDies = all {
    s.parent != "dormant",
    s' = { ...s, parent: "dormant", cold: true },
  }

  action holderFinishes = all {
    s.parentHolderAlive,
    s.parent == "dormant",
    not(s.diskFull),
    not(STDIO) or s.intentRun != s.parentRun or not(s.turnStarted) or s.turnStartEvidence == "holder_log",
    s' = { ...s, parentHolderAlive: false },
  }

  action continueParent = all {
    running,
    s.parent == "dormant",
    not(s.parentHolderAlive),
    s.parentRun == 1,
    s' = {
      ...s, parent: "starting", parentRun: 2, parentHolderAlive: true, cold: false, needsPersonTurn: false,
    },
  }

  action continuedTurnStarts = all {
    s.parent == "starting",
    s' = { ...s, parent: "working" },
  }

  action reopenParent = all {
    running,
    s.parent == "dormant",
    not(s.parentHolderAlive),
    s.parentRun == 1,
    s' = { ...s, parent: "idle", parentRun: 2, parentHolderAlive: true, cold: true, needsPersonTurn: true },
  }

  action personStartsTurn = all {
    s.parent == "idle",
    s.needsPersonTurn,
    s' = { ...s, parent: "working" },
  }

  action journalDeliveryIntent = all {
    running,
    not(s.diskFull),
    s.deliveryScheduled,
    not(consumed),
    not(reservedByWait),
    canDeliverToParent,
    canJournalIntent,
    s.attempt < 2,
    s' = {
      ...s,
      intent: "journaled",
      intentRun: s.parentRun,
      intentJournaledAfterWait: s.waitReturned,
      attempt: s.attempt + 1,
      turnStarted: false,
      turnStartEvidence: "none",
    },
  }

  action sendDelivery = all {
    running,
    not(s.diskFull),
    s.intent == "journaled",
    intentRunIsLive,
    canDeliverToParent,
    not(consumed),
    not(reservedByWait),
    s' = { ...s, intent: "sent" },
  }

  action acceptDelivery = all {
    running,
    s.intent == "sent",
    intentRunIsLive,
    s' = { ...s, intent: "accepted" },
  }

  // A wait cannot retract input already sent to the harness.
  action deliveredTurnStarts = all {
    sent,
    intentRunIsLive,
    s.parent == "idle",
    not(s.turnStarted),
    s' = {
      ...s,
      parent: "working",
      turnStarted: true,
      automaticStarts: s.automaticStarts + 1,
      automaticStartAfterWait: s.waitReturned,
    },
  }

  action holderLogsTurnStart = all {
    STDIO,
    s.turnStarted,
    s.parentHolderAlive,
    s.intentRun == s.parentRun,
    s.turnStartEvidence == "none",
    not(s.diskFull),
    s' = { ...s, turnStartEvidence: "holder_log" },
  }

  action observeServerTurnStart = all {
    not(STDIO),
    running,
    s.turnStarted,
    intentRunIsLive,
    s.turnStartEvidence == "none",
    s' = { ...s, turnStartEvidence: "server_event" },
  }

  action recordDeliveryConsumed = all {
    s.daemon != "down",
    not(s.diskFull),
    sent,
    s.turnStartEvidence != "none",
    s' = { ...s, intent: "consumed" },
  }

  // An authorized wait may arrive while an already sent turn has yet to start.
  val canOpenWait = running and not(s.waitOpen)
  val canReturnWait = running and s.waitOpen and s.reportPublished and
    (WAIT_RECORD != "atomic" or not(s.diskFull) or consumed)

  action openWait = all {
    canOpenWait,
    s' = { ...s, waitOpen: true },
  }

  action dropWait = all {
    s.waitOpen,
    s' = { ...s, waitOpen: false },
  }

  // Explicit rereads of a known consumed report do not count as a first return.
  action spawnWaitReturn = all {
    canReturnWait,
    s' = {
      ...s,
      waitOpen: false,
      waitReturned: s.waitReturned or not(consumed),
      waitReceiptPending: s.waitReceiptPending or (WAIT_RECORD == "after_reply" and not(consumed)),
      waitConsumed: s.waitConsumed or (WAIT_RECORD == "atomic" and not(consumed)),
    },
  }

  action recordWaitConsumed = all {
    running,
    not(s.diskFull),
    s.waitReceiptPending,
    s' = { ...s, waitConsumed: true, waitReceiptPending: false },
  }

  action daemonDies = all {
    s.daemon != "down",
    s' = {
      ...s,
      daemon: "down",
      deliveryScheduled: false,
      waitOpen: false,
      waitReceiptPending: false,
      daemonDiedAfterWait: s.daemonDiedAfterWait or s.waitReturned,
      turnStartEvidence: if (STDIO) s.turnStartEvidence else "none",
    },
  }

  action restart = all {
    s.daemon == "down",
    s' = { ...s, daemon: "recovering" },
  }

  val recoveryIntent =
    if (s.intent == "journaled") "not_sent"
    else if (sent and s.turnStartEvidence == "none" and (not(STDIO) or intentRunIsClosed)) "unknown"
    else s.intent

  action resumeDeliveries = all {
    s.daemon == "recovering",
    s.intent == recoveryIntent or not(s.diskFull),
    s' = {
      ...s,
      daemon: "running",
      deliveryScheduled: s.reportPublished,
      intent: recoveryIntent,
    },
  }

  action settleStoppedRun = all {
    running,
    intentRunIsClosed,
    s.intent != recoveryIntent,
    not(s.diskFull),
    s' = { ...s, intent: recoveryIntent },
  }

  action writeDiskFull = all {
    s.daemon != "down" or (STDIO and s.turnStarted and intentRunIsLive),
    not(s.diskFull),
    s' = { ...s, diskFull: true },
  }

  action freeDiskSpace = all {
    s.diskFull,
    s' = { ...s, diskFull: false },
  }

  action step = any {
    childHarnessDies,
    childHolderDies,
    endChildPrompt,
    publishReport,
    parentTurnEndsNormally,
    parentGoesCold,
    parentHolderDies,
    parentHarnessDies,
    holderFinishes,
    continueParent,
    continuedTurnStarts,
    reopenParent,
    personStartsTurn,
    journalDeliveryIntent,
    sendDelivery,
    acceptDelivery,
    deliveredTurnStarts,
    holderLogsTurnStart,
    observeServerTurnStart,
    recordDeliveryConsumed,
    openWait,
    dropWait,
    spawnWaitReturn,
    recordWaitConsumed,
    daemonDies,
    restart,
    resumeDeliveries,
    settleStoppedRun,
    writeDiskFull,
    freeDiskSpace,
  }

  val reportConsumedAtMostOnce = s.automaticStarts + (if (s.waitReturned) 1 else 0) <= 1
  val automaticDeliveryDoesNotRepeatWait = not(s.automaticStartAfterWait)
  val noNewDeliveryAfterWait = not(s.automaticStartAfterWait and s.intentJournaledAfterWait)
  val automaticDeliveryDoesNotRepeatWaitAfterCrash =
    not(s.automaticStartAfterWait and s.intentJournaledAfterWait and s.daemonDiedAfterWait)
  val noDuplicateAutomaticTurn = s.automaticStarts <= 1
  val publishedReportRescheduled = running and s.reportPublished and not(consumed) implies s.deliveryScheduled
  val loggedStartSurvives = s.turnStartEvidence == "holder_log" implies s.intent != "unknown"

  val automaticallyOwed = s.deliveryScheduled and (s.intent != "unknown" or RETRY_UNKNOWN)
  val consumedOrOwedForDelivery = running and s.reportPublished implies consumed or automaticallyOwed
  val initialLiveParentDoesNotLoseOwed =
    consumedOrOwedForDelivery or s.parent == "dormant" or s.parentRun != 1
  val consumedOrAccessible = running and not(s.diskFull) and s.reportPublished implies
    consumed or automaticallyOwed or canOpenWait or canReturnWait

  val recoverableReport = all {
    noDuplicateAutomaticTurn,
    publishedReportRescheduled,
    loggedStartSurvives,
    consumedOrAccessible,
  }

  val recoveryBeforeParentIntent =
    s.daemon == "recovering" and s.reportPublished and s.intent == "absent"
  val retriedUnsentReportStarts =
    s.attempt == 2 and s.automaticStarts == 1 and s.intent == "consumed"
  val stdioCanSettleAfterParentDied =
    s.parent == "dormant" and s.turnStartEvidence == "holder_log" and sent and running and not(s.diskFull)
}

module delivery {
  import delivery_model(STDIO = true, WAIT_RECORD = "none", RETRY_UNKNOWN = false).*
}

module delivery_wait_after_reply {
  import delivery_model(STDIO = true, WAIT_RECORD = "after_reply", RETRY_UNKNOWN = false).*
}

module delivery_wait_atomic {
  import delivery_model(STDIO = true, WAIT_RECORD = "atomic", RETRY_UNKNOWN = false).*
}

module delivery_server {
  import delivery_model(STDIO = false, WAIT_RECORD = "none", RETRY_UNKNOWN = false).*
}

module delivery_retry_unknown {
  import delivery_model(STDIO = true, WAIT_RECORD = "none", RETRY_UNKNOWN = true).*
}
