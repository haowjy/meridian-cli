// First what happens as it should, then for each rule the shortest history that breaks without it.
module remote_spawn_scenarios {
  import remote_spawn.* from "./remote_spawn"

  action begin(without: Set[Rule]): bool = s' = nothingYet(Set(1, 2), without, { connections: 4, keys: 3, returns: 2 })
  // Where one spawn has two connections of a kind, the first of them.
  def connection(i: int, k: Kind, isAnswered: bool): Set[Connection] = {
    val alike = s.net.filter(c => c.id == i and kind(c.request) == k and (c.answer != NoAnswer) == isAnswered)
    alike.filter(c => alike.forall(d => c.n <= d.n))
  }
  action arrives(i: int, k: Kind): bool = all {
    connection(i, k, false) != Set(), nondet c = connection(i, k, false).oneOf() take(c)
  }
  // The one that is still listened to, before those sent earlier.
  action lastArrives(i: int, k: Kind): bool = {
    val last = s.net.filter(c => c.id == i and kind(c.request) == k and c.answer == NoAnswer and c.waiting)
    all { last != Set(), nondet c = last.oneOf() take(c) }
  }
  action isHeard(i: int, k: Kind): bool = all {
    connection(i, k, true) != Set(), nondet c = connection(i, k, true).oneOf() hear(c)
  }
  action answerIsLost(i: int, k: Kind): bool = all {
    connection(i, k, true) != Set(), nondet c = connection(i, k, true).oneOf() lose(c)
  }
  action exchanged(i: int, r: Request): bool = send(i, r).then(arrives(i, kind(r))).then(isHeard(i, kind(r)))
  action accepted(without: Set[Rule]): bool = begin(without).then(ask(1, 1)).then(exchanged(1, Start(1)))
  action running(without: Set[Rule]): bool = accepted(without).then(start(1))
  action ended(without: Set[Rule]): bool = running(without).then(finish(1))
  action restarts(side: Side): bool = kill(side).then(restart(side))
  // It is killed, and what comes back is an older copy, in which the spawn stands like this.
  action parentIsAgain(there: bool): bool = kill(Parent)
    .then(setBackAsked(1, { ...noAsked, phase: Open, input: 1, there: there })).then(restart(Parent))
  action targetIsAgain(phase: SpawnPhase): bool = kill(Target)
    .then(setBackSpawn(1, if (phase == Unknown) noSpawn else { ...noSpawn, phase: phase, input: 1 })).then(restart(Target))
  def parentHas(i: int): AskedPhase = s.asked.get(i).phase
  def targetHas(i: int): SpawnPhase = s.spawns.get(i).phase

  // ---- as it should be ----

  run lostAnswerIsAskedAgainTest =
    begin(Set()).then(ask(1, 1)).then(send(1, Start(1))).then(arrives(1, StartKind)).then(start(1))
      .then(answerIsLost(1, StartKind)).then(restarts(Parent)).then(exchanged(1, Start(1)))
      .expect(s.seen.get(1).started == 1 and s.asked.get(1).there)
      .then(restarts(Parent)).expect(not(isDue(s, 1, Start(1))))
      .then(finish(1)).then(exchanged(1, Report))
      .expect(parentHas(1) == Reported and targetHas(1) == Taken and s.seen.get(1).reports == 1 and safety)

  run lateCopyOfASpawnStartsNothingTest =
    begin(Set()).then(ask(1, 1)).then(send(1, Start(1))).then(send(1, Start(1))).then(arrives(1, StartKind))
      .then(start(1)).then(finish(1)).then(exchanged(1, Report)).then(arrives(1, StartKind))
      // As if it came from a parent that was set back.
      .then(exchanged(1, Report)).expect(targetHas(1) == Taken and s.seen.get(1).reports == 1 and s.seen.get(1).started == 1 and safety)

  run keyWithAnotherInputIsRefusedTest =
    begin(Set()).then(ask(1, 1)).expect(fits(s, 1, 1) and not(fits(s, 1, 2)))
      .then(ask(1, 2).fail())

  run cancelOvertakesItsSpawnTest =
    begin(Set()).then(ask(1, 1)).then(send(1, Start(1))).then(cancel(1)).then(exchanged(1, Cancel))
      .expect(parentHas(1) == NeverRan and targetHas(1) == Never)
      .then(arrives(1, StartKind)).expect(targetHas(1) == Never and s.seen.get(1).started == 0 and safety)

  // The target has forgotten the cancel, but the spawn that it overtook is gone too.
  run cancelNeedsNoRecordOfItsOwnTest =
    begin(Set()).then(ask(1, 1)).then(send(1, Start(1))).then(cancel(1)).then(send(1, Cancel))
      .then(arrives(1, CancelKind)).then(restarts(Target))
      .expect(targetHas(1) == Unknown and connection(1, StartKind, false) == Set())
      .then(lose(connection(1, CancelKind, true).getOnlyElement())).then(exchanged(1, Cancel))
      .expect(parentHas(1) == NeverRan and s.seen.get(1).started == 0 and safety)

  run cancelBeforeTheStartIsKeptTest =
    accepted(Set()).then(cancel(1)).then(exchanged(1, Cancel)).then(restarts(Target))
      .expect(parentHas(1) == Open).then(start(1).fail())

  run aSpawnThatIsCancelledBeforeItStartsReportsThatTest =
    accepted(Set()).then(cancel(1)).then(exchanged(1, Cancel)).expect(parentHas(1) == Open)
      .then(finish(1)).then(exchanged(1, Report))
      .expect(parentHas(1) == Reported and s.seen.get(1).started == 0 and safety)

  run cancelOfARunningSpawnBringsItsReportTest =
    running(Set()).then(cancel(1)).then(exchanged(1, Cancel)).then(restarts(Target))
      .expect(s.spawns.get(1).cancelled and parentHas(1) == Open)
      .then(finish(1)).then(exchanged(1, Report))
      .expect(parentHas(1) == Reported and s.asked.get(1).cancel == CancelDone and safety)

  run refusalStaysOneOnceTheDrainIsCalledOffTest =
    begin(Set()).then(ask(1, 1)).then(send(1, Start(1))).then(send(1, Start(1))).then(drain(Target, true))
      .then(lastArrives(1, StartKind)).then(isHeard(1, StartKind)).then(drain(Target, false))
      .then(arrives(1, StartKind))
      .expect(parentHas(1) == NeverRan and targetHas(1) == Never and safety)

  run onlyASpawnThatWasNeverSentFailsAtOnceTest =
    begin(Set()).then(ask(1, 1)).then(failFast(1)).expect(parentHas(1) == NeverRan)
      .then(ask(2, 1)).then(send(2, Start(1))).then(failFast(2).fail())

  run aRestartedParentCannotTellSoItAsksTest =
    begin(Set()).then(ask(1, 1)).then(restarts(Parent)).expect(canSend(s, 1, Start(1)))
      .then(failFast(1).fail())

  run reportIsDeliveredOnceThoughItsAnswerIsLostTest =
    ended(Set()).then(send(1, Report)).then(arrives(1, ReportKind)).then(answerIsLost(1, ReportKind))
      .then(restarts(Target)).then(restarts(Parent)).expect(targetHas(1) == Ended and parentHas(1) == Reported)
      .then(exchanged(1, Report))
      .expect(targetHas(1) == Taken and s.seen.get(1).reports == 1 and s.seen.get(1).ends == 1 and safety)

  run targetComesBackAfterTheOwnerGaveUpTest =
    running(Set()).then(kill(Target)).then(tell(1)).then(giveUp(1)).then(restarts(Parent)).then(restart(Target))
      .then(exchanged(1, Cancel)).then(finish(1)).then(exchanged(1, Report))
      .expect(parentHas(1) == Gone and s.asked.get(1).cancel == CancelDone and targetHas(1) == Taken
        and s.seen.get(1).ends == 1 and s.seen.get(1).reports == 0 and safety)

  run aReportForWhatTheParentForgotIsTakenTest =
    running(Set()).then(giveUp(1)).then(forgetAsked(1)).then(finish(1)).then(exchanged(1, Report))
      .expect(targetHas(1) == Taken and parentHas(1) == NotAsked and s.seen.get(1).ends == 1 and safety)

  run parentIsToldOnceTest =
    running(Set()).then(kill(Target)).then(tell(1)).then(restarts(Parent)).then(tell(1).fail())

  run toldAndStillOwedTest =
    running(Set()).then(kill(Target)).then(tell(1)).then(restart(Target)).then(finish(1)).then(exchanged(1, Report))
      .expect(s.seen.get(1).notices == 1 and s.seen.get(1).reports == 1 and safety)

  run trustRemovedBeforeTheRequestIsReadTest =
    begin(Set()).then(ask(1, 1)).then(send(1, Start(1))).then(distrust(Target)).then(arrives(1, StartKind).fail())

  run trustRemovedBeforeTheStartTest = accepted(Set()).then(distrust(Target)).then(start(1).fail())

  run trustGivenAgainBringsTheReportTest =
    accepted(Set()).then(distrust(Target)).then(finish(1)).expect(not(canSend(s, 1, Report)))
      .then(trust(Target)).then(distrust(Parent)).expect(not(canSend(s, 1, Report)))
      .then(trust(Parent)).then(exchanged(1, Report)).expect(s.seen.get(1).reports == 1 and safety)

  run anAnswerFromAMachineNoLongerTrustedCountsForNothingTest =
    ended(Set()).then(send(1, Report)).then(arrives(1, ReportKind)).then(distrust(Target))
      .then(isHeard(1, ReportKind).fail())

  run newKeysOnBothSidesTest =
    running(Set()).then(enrollAgain(Parent)).then(enrollAgain(Target)).then(finish(1))
      .expect(not(canSend(s, 1, Report))).then(trust(Target)).then(trust(Parent)).then(exchanged(1, Report))
      .expect(s.seen.get(1).started == 1 and s.seen.get(1).reports == 1 and safety)

  run drainedOnceNothingIsOwedTest =
    accepted(Set()).then(drain(Target, true)).expect(not(drained(s, Target)))
      .then(start(1)).then(finish(1)).then(restarts(Target)).expect(not(drained(s, Target)))
      .then(exchanged(1, Report)).then(restarts(Target)).expect(drained(s, Target))
      .then(ask(2, 1)).then(exchanged(2, Start(1)))
      .expect(drained(s, Target) and parentHas(2) == NeverRan and s.seen.get(2).started == 0 and safety)

  run parentIsDrainedOnceItsSpawnsElsewhereAreOverTest =
    running(Set()).then(drain(Parent, true)).then(cancel(1)).then(exchanged(1, Cancel))
      .expect(not(drained(s, Parent))).then(ask(2, 1).fail())

  run whatTheHubSaysEndsNothingTest =
    running(Set()).then(hubSays(SaysRevoked)).then(hubSays(SaysRemoved)).expect(parentHas(1) == Open)
      .then(finish(1)).then(exchanged(1, Report)).expect(parentHas(1) == Reported and safety)

  run whatIsOwedIsNotForgottenTest = ended(Set()).then(forgetSpawn(1).fail())

  run bothForgetWhatIsSettledTest =
    ended(Set()).then(exchanged(1, Report)).then(forgetSpawn(1)).then(forgetAsked(1))
      .expect(parentHas(1) == NotAsked and targetHas(1) == Unknown and safety)

  // Removing the trust is how the target's owner says that a parent won't come back.
  run whatAnUntrustedParentIsOwedHoldsUpNoDrainTest =
    ended(Set()).then(drain(Target, true)).expect(not(drained(s, Target)))
      .then(distrust(Target)).expect(drained(s, Target) and not(canSend(s, 1, Report)) and safety)
      .then(trust(Target)).expect(not(drained(s, Target)))

  // What is put back is an older copy of the parent, which still waits, though its report was taken.
  run aParentThatIsSetBackGetsItsReportAgainTest =
    ended(Set()).then(exchanged(1, Report)).then(parentIsAgain(true)).expect(parentHas(1) == Open and targetHas(1) == Taken and nobodyWaitsForEver)
      .then(exchanged(1, Known)).expect(targetHas(1) == Ended)
      .then(exchanged(1, Report)).expect(parentHas(1) == Reported and targetHas(1) == Taken and safety)

  run aParentThatIsSetBackToBeforeTheAnswerAsksForTheStartAgainTest =
    ended(Set()).then(exchanged(1, Report)).then(parentIsAgain(false)).then(exchanged(1, Start(1))).expect(targetHas(1) == Ended and s.seen.get(1).started == 1)
      .then(exchanged(1, Report)).expect(parentHas(1) == Reported and safety)

  run aCancelOfWhatIsOverBringsItsReportAgainTest =
    ended(Set()).then(exchanged(1, Report)).then(parentIsAgain(true)).then(cancel(1)).then(exchanged(1, Cancel)).then(exchanged(1, Report))
      .expect(parentHas(1) == Reported and targetHas(1) == Taken and safety)

  run aTargetThatIsSetBackToBeforeTheStartSaysSoTest =
    running(Set())
      .then(targetIsAgain(Unknown))
      .expect(not(isDue(s, 1, Start(1)))).then(exchanged(1, Known))
      .expect(parentHas(1) == NeverRan and targetHas(1) == Never and s.seen.get(1).started == 0 and safety)

  run aTargetThatIsSetBackReportsAgainTest =
    ended(Set()).then(exchanged(1, Report))
      .then(targetIsAgain(Running))
      .then(finish(1)).then(exchanged(1, Report))
      .expect(targetHas(1) == Taken and s.seen.get(1).reports == 1 and s.seen.get(1).ends == 1 and safety)

  run aCancelIsSaidAgainToATargetThatIsSetBackTest =
    running(Set()).then(cancel(1)).then(exchanged(1, Cancel))
      .then(targetIsAgain(Running)).expect(not(s.spawns.get(1).cancelled)).then(exchanged(1, Cancel))
      .expect(s.spawns.get(1).cancelled and safety)

  // It is asked once for each time that either side was away.
  run whatIsKnownIsNotAskedAgainTest =
    running(Set()).then(exchanged(1, Known)).expect(not(isDue(s, 1, Known))).then(restarts(Parent)).then(exchanged(1, Known))
      .expect(not(isDue(s, 1, Known))).then(restarts(Target)).expect(isDue(s, 1, Known))

  // ---- without a rule ----

  run withoutAskAfterReturnAParentThatIsSetBackWaitsTest =
    ended(Set(AskAfterReturn)).then(exchanged(1, Report)).then(parentIsAgain(true))
      .expect(not(nobodyWaitsForEver))

  run withoutAskAfterReturnTheParentOfATargetThatIsSetBackWaitsTest =
    running(Set(AskAfterReturn))
      .then(targetIsAgain(Unknown)).expect(not(nobodyWaitsForEver))

  run withoutOweAgainTest =
    ended(Set(OweAgain)).then(exchanged(1, Report)).then(parentIsAgain(true)).then(exchanged(1, Known)).expect(not(nobodyWaitsForEver))

  run withoutAskedKeptTest =
    begin(Set(AskedKept)).then(ask(1, 1)).then(send(1, Start(1))).then(arrives(1, StartKind)).then(kill(Parent))
      .expect(not(nothingRunsUnknown))

  run withoutCancelKeptTest =
    running(Set(CancelKept)).then(cancel(1)).then(kill(Parent)).expect(not(nobodyWaitsForEver))

  run withoutEndKeptTest =
    ended(Set(EndKept)).then(send(1, Report)).then(arrives(1, ReportKind)).then(isHeard(1, ReportKind))
      .then(kill(Parent)).expect(not(noReportLost))

  run withoutGiveUpKeptTest =
    ended(Set(GiveUpKept)).then(giveUp(1)).then(restarts(Parent)).then(exchanged(1, Report))
      .expect(not(endsOnce))

  run withoutToldKeptTest =
    running(Set(ToldKept)).then(tell(1)).then(restarts(Parent)).then(tell(1)).expect(not(toldOnce))

  run withoutAcceptedKeptTest =
    accepted(Set(AcceptedKept)).then(restarts(Target)).then(exchanged(1, Known)).expect(not(onlyAnOlderCopyForgets))

  run withoutStartedKeptTest =
    running(Set(StartedKept)).then(restarts(Target)).then(start(1)).expect(not(startsOnce))

  run withoutCancelTakenKeptTest =
    accepted(Set(CancelTakenKept)).then(cancel(1)).then(exchanged(1, Cancel)).then(restarts(Target)).then(start(1))
      .expect(not(neverRanIsFinal))

  // As the design has it: a refusal is an answer and nothing more.
  run withoutRefusalRememberedARefusedSpawnStartsTest =
    begin(Set(RefusalRemembered)).then(ask(1, 1)).then(send(1, Start(1))).then(send(1, Start(1)))
      .then(drain(Target, true)).then(lastArrives(1, StartKind)).then(isHeard(1, StartKind))
      .then(drain(Target, false)).then(arrives(1, StartKind)).then(start(1)).expect(not(neverRanIsFinal))

  run withoutRefusalRememberedACancelIsOvertakenTest =
    begin(Set(RefusalRemembered)).then(ask(1, 1)).then(send(1, Start(1))).then(cancel(1)).then(exchanged(1, Cancel))
      .then(arrives(1, StartKind)).then(start(1)).expect(not(neverRanIsFinal))

  run withoutTakenKeptTest =
    ended(Set(TakenKept)).then(exchanged(1, Report)).then(kill(Target)).expect(not(settledStaysSettled))

  run withoutOneInputPerKeyTest =
    begin(Set(OneInputPerKey)).then(ask(1, 1)).then(ask(1, 2)).then(exchanged(1, Start(2))).then(start(1))
      .expect(not(runsWhatWasAsked))

  // As the design has it: the parent fetches the report, has it, and nobody asks again for the acknowledgement.
  run withoutAskUntilAnsweredTest =
    ended(Set(AskUntilAnswered)).then(send(1, Report)).then(arrives(1, ReportKind)).then(answerIsLost(1, ReportKind))
      .expect(parentHas(1) == Reported and not(nobodyWaitsForEver))

  run withoutOnlyAnswersSettleTest =
    ended(Set(OnlyAnswersSettle)).then(send(1, Report)).expect(not(noReportLost))

  run withoutFailOnlyUnsentTest =
    begin(Set(FailOnlyUnsent)).then(ask(1, 1)).then(send(1, Start(1))).then(failFast(1))
      .then(arrives(1, StartKind)).then(start(1)).expect(not(neverRanIsFinal))

  // As the design has it: giving up also ends a cancel that wasn't acknowledged.
  run withoutGiveUpCancelsTest =
    running(Set(GiveUpCancels)).then(giveUp(1)).expect(not(nobodyWaitsForEver))

  run withoutTrustWhenDoneTheTargetStartsTest =
    accepted(Set(TrustWhenDone)).then(distrust(Target)).then(start(1)).expect(not(onlyTrusted))

  run withoutTrustWhenDoneTheParentTakesAReportTest =
    ended(Set(TrustWhenDone)).then(send(1, Report)).then(distrust(Parent)).then(arrives(1, ReportKind))
      .expect(not(onlyTrusted))

  run withoutRecordsByMachineTest =
    begin(Set(RecordsByMachine)).then(ask(1, 1)).then(send(1, Start(1))).then(arrives(1, StartKind)).then(start(1))
      .then(answerIsLost(1, StartKind)).then(enrollAgain(Parent)).then(trust(Target)).then(exchanged(1, Start(1))).then(start(1)).expect(not(startsOnce))

  run withoutDrainRefusesTest =
    begin(Set(DrainRefuses)).then(drain(Target, true)).expect(drained(s, Target))
      .then(ask(1, 1)).then(exchanged(1, Start(1))).then(start(1)).expect(not(drainTakesNothing))

  run withoutDrainCountsAllTheTargetOwesTest =
    ended(Set(DrainCountsAll)).then(drain(Target, true)).expect(drained(s, Target) and not(drainedOwesNothing))

  run withoutDrainCountsAllTheParentWaitsTest =
    running(Set(DrainCountsAll)).then(cancel(1)).then(drain(Parent, true))
      .expect(drained(s, Parent) and not(drainedOwesNothing))

  run withoutHubEndsNothingTest =
    running(Set(HubEndsNothing)).then(hubSays(SaysRemoved)).expect(not(onlyTheOwnerGivesUp))

  run withoutKeepWhatIsOwedTest =
    ended(Set(KeepWhatIsOwed)).then(forgetSpawn(1)).expect(not(noReportLost))

  run withoutForgetInQuietASecondProcessStartsTest =
    begin(Set(ForgetInQuiet)).then(ask(1, 1)).then(send(1, Start(1))).then(send(1, Start(1)))
      .then(arrives(1, StartKind)).then(start(1)).then(finish(1)).then(exchanged(1, Report)).then(forgetSpawn(1))
      .then(arrives(1, StartKind)).then(start(1)).expect(not(startsOnce))

  // The answer is what comes late here, after the target has been restarted and has accepted.
  run withoutLatestIsHeardARefusedSpawnStartsTest =
    begin(Set(LatestIsHeard)).then(ask(1, 1)).then(drain(Target, true)).then(send(1, Start(1)))
      .then(arrives(1, StartKind)).then(restarts(Target)).then(drain(Target, false)).then(send(1, Start(1)))
      .then(arrives(1, StartKind)).then(isHeard(1, StartKind)).then(start(1)).expect(not(neverRanIsFinal))
}
