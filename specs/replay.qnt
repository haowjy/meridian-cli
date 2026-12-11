module replay_model {
  const INDEX_WRITE: str
  const TWO_FACTS: bool
  const MACHINE_CRASH: bool

  // There is one slot per possible fact. The offset is zero until the fact is appended.
  type Journal = {
    size: int,
    turnOffset: int,
    deliveryOffset: int,
    exitOffset: int,
    exitSource: int,
    duplicate: bool,
  }

  type Replay = {
    daemon: str,
    holderAlive: bool,
    harnessAlive: bool,
    diskFull: bool,
    logLast: int,
    exitLine: int,
    logSynced: bool,
    logTorn: bool,
    journal: Journal,
    journalTorn: bool,
    logRead: int,
    lastDeltaRead: int,
    rereadDelta: bool,
    journalPartWritten: bool,
    indexOffset: int,
    indexAppliedThrough: int,
    indexDuplicated: bool,
    indexSkipped: bool,
    indexPending: bool,
  }

  var s: Replay

  action init = s' = {
    daemon: "following",
    holderAlive: true,
    harnessAlive: true,
    diskFull: false,
    logLast: 0,
    exitLine: 0,
    logSynced: false,
    logTorn: false,
    journal: {
      size: 0,
      turnOffset: 0,
      deliveryOffset: 0,
      exitOffset: 0,
      exitSource: 0,
      duplicate: false,
    },
    journalTorn: false,
    logRead: 0,
    lastDeltaRead: 0,
    rereadDelta: false,
    journalPartWritten: false,
    indexOffset: 0,
    indexAppliedThrough: 0,
    indexDuplicated: false,
    indexSkipped: false,
    indexPending: false,
  }

  val canAppendOutput = s.holderAlive and s.harnessAlive and s.logLast < 3
  val canAppendExit = s.holderAlive and not(s.harnessAlive) and s.exitLine == 0
  val logFollowing = s.daemon == "following" or s.daemon == "replaying_log"
  val journalFollowing = s.daemon == "following" or s.daemon == "replaying_journal"

  // A torn fragment is invalid even after the writer separates it from the next append.
  // Logical offsets count valid journal lines. Recovery keeps the last valid boundary.
  action appendOutput = all {
    canAppendOutput,
    not(s.diskFull),
    s' = { ...s, logLast: s.logLast + 1, logTorn: false },
  }

  action appendExit = all {
    canAppendExit,
    not(s.diskFull),
    s' = { ...s, logLast: s.logLast + 1, exitLine: s.logLast + 1, logTorn: false },
  }

  action syncExit = all {
    s.holderAlive,
    s.exitLine > 0,
    not(s.diskFull),
    s' = { ...s, logSynced: true, holderAlive: false },
  }

  action harnessDies = all {
    s.harnessAlive,
    s' = { ...s, harnessAlive: false },
  }

  action holderDies = all {
    s.holderAlive,
    s' = { ...s, holderAlive: false },
  }

  action holderDiesMidAppend = all {
    canAppendOutput or canAppendExit,
    s' = { ...s, holderAlive: false, logTorn: true },
  }

  val nextLogLine = s.logRead + 1
  val nextLineIsExit = nextLogLine == s.exitLine
  val nextLineHasFacts = nextLogLine == 1 or nextLineIsExit
  val canAppendJournal = logFollowing and nextLogLine <= s.logLast and nextLineHasFacts

  action readDelta = all {
    logFollowing,
    nextLogLine <= s.logLast,
    not(nextLineHasFacts),
    s' = {
      ...s,
      logRead: nextLogLine,
      lastDeltaRead: if (nextLogLine > s.lastDeltaRead) nextLogLine else s.lastDeltaRead,
      rereadDelta: s.rereadDelta or nextLogLine <= s.lastDeltaRead,
    },
  }

  action appendJournal = {
    val offset = s.journal.size + 1
    val journal = { ...s.journal, size: offset }
    val otherFactPending = TWO_FACTS and not(nextLineIsExit) and not(s.journalPartWritten)
    val nextJournal =
      if (nextLineIsExit) {
        ...journal,
        exitOffset: offset,
        exitSource: nextLogLine,
        duplicate: journal.duplicate or journal.exitOffset > 0,
      } else if (s.journalPartWritten) {
        ...journal,
        deliveryOffset: offset,
        duplicate: journal.duplicate or journal.deliveryOffset > 0,
      } else {
        ...journal,
        turnOffset: offset,
        duplicate: journal.duplicate or journal.turnOffset > 0,
      }
    all {
      canAppendJournal,
      not(s.diskFull),
      s' = {
        ...s,
        journal: nextJournal,
        journalTorn: false,
        logRead: if (otherFactPending) s.logRead else nextLogLine,
        journalPartWritten: otherFactPending,
      },
    }
  }

  val indexFileLength = s.journal.size
  val canWriteIndex =
    journalFollowing and (s.indexPending or s.indexOffset < indexFileLength)

  // This projection models a non-idempotent total. Reapplying a journal line changes it.
  action writeIndex = {
    val writeRow = INDEX_WRITE == "atomic" or (INDEX_WRITE == "row_first") != s.indexPending
    val advanceOffset = INDEX_WRITE == "atomic" or not(writeRow)
    val row = if (s.indexPending and INDEX_WRITE == "offset_first") s.indexOffset else s.indexOffset + 1
    all {
      canWriteIndex,
      not(s.diskFull),
      s' = {
        ...s,
        indexAppliedThrough:
          if (writeRow and row > s.indexAppliedThrough) row else s.indexAppliedThrough,
        indexDuplicated: s.indexDuplicated or (writeRow and row <= s.indexAppliedThrough),
        indexSkipped: s.indexSkipped or (writeRow and row > s.indexAppliedThrough + 1),
        indexOffset: if (advanceOffset) s.indexOffset + 1 else s.indexOffset,
        indexPending: INDEX_WRITE != "atomic" and not(s.indexPending),
      },
    }
  }

  action writeDiskFull = all {
    not(s.diskFull),
    canAppendOutput or canAppendExit or canAppendJournal or canWriteIndex,
    nondet partial = Set("none", "log", "journal").oneOf()
    all {
      partial == "log" implies (canAppendOutput or canAppendExit),
      partial == "journal" implies canAppendJournal,
      s' = {
        ...s,
        diskFull: true,
        logTorn: s.logTorn or partial == "log",
        journalTorn: s.journalTorn or partial == "journal",
      },
    },
  }

  action freeDiskSpace = all {
    s.diskFull,
    s' = { ...s, diskFull: false },
  }

  action daemonDies = all {
    s.daemon != "down",
    s' = { ...s, daemon: "down", logRead: 0, journalPartWritten: false, indexPending: false },
  }

  action daemonDiesMidJournalAppend = all {
    canAppendJournal,
    s' = {
      ...s,
      daemon: "down",
      journalTorn: true,
      logRead: 0,
      journalPartWritten: false,
      indexPending: false,
    },
  }

  // Flushed but unsynced file tails may survive or vanish independently.
  // The SQLite transaction can survive while a journal append does not.
  action machineDies = all {
    MACHINE_CRASH,
    s.daemon != "down" or s.holderAlive or s.harnessAlive,
    nondet logKept = 0.to(s.logLast).oneOf()
    nondet journalKept = 0.to(indexFileLength).oneOf()
    nondet partialLog = Set(false, true).oneOf()
    nondet partialJournal = Set(false, true).oneOf()
    all {
      s.logSynced implies logKept == s.logLast,
      partialLog implies (logKept < s.logLast or s.logTorn),
      partialJournal implies (journalKept < indexFileLength or s.journalTorn),
      s' = {
        ...s,
        daemon: "down",
        holderAlive: false,
        harnessAlive: false,
        logLast: logKept,
        exitLine: if (s.exitLine <= logKept) s.exitLine else 0,
        logTorn: partialLog,
        journal: {
          ...s.journal,
          size: journalKept,
          turnOffset: if (s.journal.turnOffset <= journalKept) s.journal.turnOffset else 0,
          deliveryOffset: if (s.journal.deliveryOffset <= journalKept) s.journal.deliveryOffset else 0,
          exitOffset: if (s.journal.exitOffset <= journalKept) s.journal.exitOffset else 0,
          exitSource: if (s.journal.exitOffset <= journalKept) s.journal.exitSource else 0,
        },
        journalTorn: partialJournal,
        logRead: 0,
        lastDeltaRead: 0,
        journalPartWritten: false,
        indexPending: false,
      },
    },
  }

  action restart = all {
    s.daemon == "down",
    s' = {
      ...s,
      daemon: "replaying_log",
      logRead:
        if (s.journal.exitOffset > 0) s.journal.exitSource
        else if (s.journal.turnOffset > 0 or s.journal.deliveryOffset > 0) 1
        else 0,
    },
  }

  action finishLogReplay = all {
    s.daemon == "replaying_log",
    s.logRead >= s.logLast,
    s' = { ...s, daemon: "replaying_journal" },
  }

  action finishJournalReplay = all {
    s.daemon == "replaying_journal",
    s.indexOffset >= indexFileLength,
    not(s.indexPending),
    s' = { ...s, daemon: "following" },
  }

  action step = any {
    appendOutput,
    appendExit,
    syncExit,
    harnessDies,
    holderDies,
    holderDiesMidAppend,
    readDelta,
    appendJournal,
    writeIndex,
    writeDiskFull,
    freeDiskSpace,
    daemonDies,
    daemonDiesMidJournalAppend,
    machineDies,
    restart,
    finishLogReplay,
    finishJournalReplay,
  }

  val journalAppliesOnce = not(s.journal.duplicate)
  val journalSkipsNothing = all {
    (s.logRead > 0 and s.exitLine != 1) implies s.journal.turnOffset > 0,
    (s.logRead > 0 and s.exitLine != 1 and TWO_FACTS) implies s.journal.deliveryOffset > 0,
    (s.exitLine > 0 and s.exitLine <= s.logRead) implies s.journal.exitSource == s.exitLine,
  }

  val indexAppliesOnce = not(s.indexDuplicated)
  val indexSkipsNothing = s.daemon == "following" and not(s.indexPending) implies
    not(s.indexSkipped) and s.indexOffset <= s.indexAppliedThrough
  val journalHasSource = s.daemon == "following" implies
    s.journal.exitSource <= s.logLast and
    ((s.journal.turnOffset > 0 or s.journal.deliveryOffset > 0) implies s.logLast >= 1)
  val indexHasSource = s.daemon == "following" implies
    s.indexOffset <= indexFileLength and s.indexAppliedThrough <= indexFileLength
  val tornLogPreservesSource = not(s.logTorn) or journalHasSource

  val noDeltaReread = not(s.rereadDelta)
}

module replay {
  import replay_model(INDEX_WRITE = "atomic", TWO_FACTS = false, MACHINE_CRASH = false).*
}

module replay_row_first {
  import replay_model(INDEX_WRITE = "row_first", TWO_FACTS = false, MACHINE_CRASH = false).*
}

module replay_offset_first {
  import replay_model(INDEX_WRITE = "offset_first", TWO_FACTS = false, MACHINE_CRASH = false).*
}

module replay_two_facts {
  import replay_model(INDEX_WRITE = "atomic", TWO_FACTS = true, MACHINE_CRASH = false).*
}

module replay_machine_crash {
  import replay_model(INDEX_WRITE = "atomic", TWO_FACTS = false, MACHINE_CRASH = true).*
}
