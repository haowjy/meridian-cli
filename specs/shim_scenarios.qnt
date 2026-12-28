module shim_scenarios {
  import shim_engine.* from "./shim_engine"
  import shim_delivery.* from "./shim_delivery"
  import shim_protocol.* from "./shim_protocol"

  action boot(i: int, asks: bool): bool =
    journal(i, asks).then(spawn(i)).then(lockLog(i)).then(connect(i)).then(authorize(i))
  action receive(i: int, n: int): bool =
    send(i, n).then(take(i)).then(act(i)).then(read(i)).then(read(i))
  action launch(i: int, asks: bool): bool = boot(i, asks).then(receive(i, 0)).then(releaseCli(i))
  action starts(i: int, k: int): bool =
    offer(i, k).then(writeCli(i)).then(member(i)).then(read(i)).then(read(i))
  action saved(i: int): bool = saves(i).then(read(i))
  action finishes(i: int, o: Outcome): bool = executionEnd(i, o).then(saveAnswer(i)).then(read(i))
  action openA(mode: Mode, check: bool): bool =
    initAs(mode, check).then(launch(1, true)).then(receive(1, 1)).then(starts(1, 1))
  action followA(mode: Mode, check: bool): bool =
    openA(mode, check).then(finishes(1, Completed))
  action debtReady(asks: bool): bool =
    followA(Claude, false).then(journal(2, asks)).then(startTimeout(2))

  run inProcessShimDeathNeedsNoPidTest =
    initAs(InProcess, false).then(boot(1, true)).then(receive(1, 0))
      .expect(at(1).ran and at(1).record == NoRecord)
      .then(shimDies(1)).then(cleanup(1)).then(finishDead(1))
      .expect(gone(at(1)) and at(1).record == Claimed and safety)

  run beforeAuthorizationTest =
    initAs(Claude, false).then(journal(1, true)).then(spawn(1)).then(lockLog(1))
      .then(connect(1)).then(cascade(1)).then(finishCancel)
      .expect(launchAndCancel and not(at(1).authorized) and at(1).taken == Set())

  run sendsBeforeCancelTakesAfterTest =
    initAs(Claude, false).then(boot(1, true)).then(send(1, 0)).then(cascade(1))
      .then(take(1)).then(act(1)).then(releaseCli(1))
      .expect(at(1).cli and not(s.cancelComplete))
      .then(send(1, 2)).then(take(1)).then(act(1)).then(exit(1))
      .then(read(1)).then(read(1)).then(read(1)).then(read(1)).then(read(1))
      .then(finishCancel).expect(launchAndCancel and s.cancelComplete and at(1).view.exited)

  run cancelGapTest =
    initAs(Claude, false).then(boot(1, true)).then(cascade(1)).then(daemonDies).then(restart)
      .then(recovered).then(connect(1)).then(send(1, 2)).then(take(1)).then(act(1))
      .then(exit(1)).then(read(1)).then(read(1)).then(read(1)).then(finishCancel)
      .expect(at(1).taken == Set(2) and not(at(1).ran) and s.cancelComplete and safety)

  run cancelledShimDrainsQueuedBTest =
    openA(Claude, false)
      .then(enqueue(1, Give({ ...ordinary(Request), mayJoin: false }))).then(receive(1, 2))
      .then(disconnect(1)).then(cascade(1)).then(finishes(1, Completed))
      .then(starts(1, 2)).then(finishes(1, Completed))
      .expect(at(1).view.mail.get(2).answered and not(s.cancelComplete))
      .then(connect(1)).then(receive(1, 3)).then(exit(1)).then(read(1)).then(finishCancel)
      .expect(s.cancelComplete and safety)

  run cancelCascadeAndLaterWorkTest =
    openA(Claude, false).then(launch(2, true)).then(launch(3, true))
      .then(cascade(1)).then(daemonDies).then(shimDies(2)).then(restart)
      .then(recovered).then(cleanup(2)).then(finishDead(2)).then(journal(4, false))
      .then(spawn(4)).then(lockLog(4)).then(connect(4)).then(authorize(4))
      .then(receive(4, 0)).then(releaseCli(4))
      .expect(s.covered == Set(1, 2, 3) and at(4).cli and not(s.cancelComplete))
      .then(closeDeadline(1)).then(cleanup(1)).then(closeDeadline(3)).then(cleanup(3))
      .then(finishCancel).expect(at(4).cli and at(4).assignment == Open and safety)

  run deduplicatesReplayTest =
    initAs(Claude, false).then(boot(1, true))
      .then(send(1, 0)).then(take(1)).then(act(1))
      .then(disconnect(1)).then(connect(1)).then(send(1, 0)).then(take(1))
      .then(read(1)).then(read(1)).then(releaseCli(1))
      .expect(at(1).log == [Taken(0), Applied(0)] and at(1).ran and safety)

  run interruptABCThroughRestartTest =
    openA(Claude, false).then(enqueue(1, Interrupt(1))).then(receive(1, 2))
      .then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 3))
      .then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 4))
      .then(enqueue(1, Interrupt(3))).then(daemonDies).then(restart).then(recovered)
      .then(connect(1)).then(receive(1, 5)).then(finishes(1, Cancelled)).then(starts(1, 4))
      .expect(at(1).view.mail.get(3).status == Withdrawn and at(1).view.members == Set(4) and safety)

  run interruptedSendingTakesLaterTest =
    openA(Claude, false).then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2))
      .then(offer(1, 2)).then(writeCli(1)).then(read(1))
      .then(enqueue(1, Interrupt(2))).then(receive(1, 3))
      .expect(at(1).engine.mail.get(2).interrupted and not(at(1).engine.interrupting))
      .then(finishes(1, Completed)).then(member(1)).then(read(1)).then(finishes(1, Cancelled))
      .expect(at(1).view.mail.get(1).answered and not(at(1).view.mail.get(2).answered) and safety)

  // While the core keeps the interrupt, or on the interrupt's way. The next execution isn't interrupted.
  run executionCompletesBeforeItsInterruptTest =
    openA(Codex, false).then(enqueue(1, Interrupt(1))).then(receive(1, 2))
      .expect(at(1).engine.interrupting).then(finishes(1, Completed))
      .then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 3)).then(starts(1, 3))
      .expect(at(1).view.mail.get(1).answered and at(1).view.members == Set(3)
        and not(at(1).engine.interrupting) and safety)

  run joinedMessagesAreInterruptedTogetherTest =
    openA(Codex, false).then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2))
      .then(starts(1, 2)).then(enqueue(1, Interrupt(2))).then(receive(1, 3))
      .then(finishes(1, Cancelled)).then(finishAssignment(1))
      .expect(at(1).view.mail.get(1).interrupted and at(1).view.mail.get(2).interrupted
        and at(1).assignment == AssignmentCancelled and safety)

  run interruptedFollowupRequestDoesNotCountAsAnsweredTest =
    followA(Claude, false).then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2))
      .then(enqueue(1, Interrupt(2))).then(receive(1, 3)).then(finishAssignment(1))
      .expect(at(1).view.mail.get(1).answered and at(1).view.mail.get(2).status == Withdrawn
        and interruptedRequests(at(1)) == Set(2) and not(at(1).view.mail.get(2).answered)
        and at(1).assignment == AssignmentCancelled and safety)

  run acceptedSteerUnknownAfterCompletedTest =
    openA(Codex, false).then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2))
      .then(offer(1, 2)).then(writeCli(1)).then(read(1))
      .then(executionEnd(1, Completed)).then(read(1)).then(saveAnswer(1)).then(read(1))
      .then(finishAssignment(1)).expect(at(1).view.mail.get(2).status == Unknown
        and at(1).view.mail.get(1).answered and at(1).assignment == AssignmentFailed and safety)

  run acceptedSteerUnknownAfterInterruptTest =
    openA(Codex, false).then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2))
      .then(offer(1, 2)).then(writeCli(1)).then(read(1))
      .then(enqueue(1, Interrupt(1))).then(receive(1, 3))
      .then(executionEnd(1, Cancelled)).then(read(1)).then(saveAnswer(1)).then(read(1))
      .then(finishAssignment(1)).expect(at(1).view.mail.get(2).status == Unknown
        and at(1).assignment == AssignmentCancelled and safety)

  run refusedSteerCanBeRetriedButUnknownCannotTest =
    openA(Codex, false).then(enqueue(1, Give(ordinary(Note)))).then(receive(1, 2))
      .then(offer(1, 2)).then(writeCli(1)).then(refuse(1)).then(read(1)).then(read(1))
      .expect(at(1).view.mail.get(2).status == Waiting and canOffer(at(1).engine, 2))
      .then(offer(1, 2)).then(writeCli(1)).then(failedWrite(1, true)).then(read(1)).then(read(1))
      .expect(at(1).view.mail.get(2).status == Unknown and not(canOffer(at(1).engine, 2)) and safety)

  run joinableOvertakesWaitingNonJoinableTest =
    openA(Claude, false)
      .then(enqueue(1, Give({ purpose: Request, mayJoin: false }))).then(receive(1, 2))
      .then(enqueue(1, Give(ordinary(Note)))).then(receive(1, 3))
      .expect(not(canOffer(at(1).engine, 2)) and canOffer(at(1).engine, 3))
      .then(starts(1, 3)).expect(at(1).view.members == Set(1, 3))
      .then(finishes(1, Completed)).then(starts(1, 2))
      .expect(at(1).view.members == Set(2) and safety)

  run laterMessageJoinsExecutionStartedByNonJoinableTest =
    followA(Claude, false).then(enqueue(1, Give({ purpose: Request, mayJoin: false })))
      .then(receive(1, 2)).then(starts(1, 2))
      .then(enqueue(1, Give(ordinary(Note)))).then(receive(1, 3)).then(starts(1, 3))
      .expect(at(1).view.members == Set(2, 3) and safety)

  run interruptWithoutATargetEndsTheExecutionAMessageJustJoinedTest =
    followA(Claude, false).then(autonomous(1)).then(read(1))
      .then(enqueue(1, Give(ordinary(Note)))).then(receive(1, 2))
      .then(enqueue(1, Interrupt(-1))).then(starts(1, 2))
      .expect(at(1).engine.members == Set(2) and not(at(1).engine.interrupting))
      .then(receive(1, 3)).expect(at(1).engine.interrupting and safety)

  run interruptedNoteDoesNotCancelAnsweredRequestTest =
    followA(Claude, false).then(enqueue(1, Give(ordinary(Note)))).then(receive(1, 2))
      .then(enqueue(1, Interrupt(2))).then(receive(1, 3)).then(finishAssignment(1))
      .expect(at(1).view.mail.get(2).interrupted and at(1).assignment == Ok and safety)

  action textWithPermission: bool =
    openA(Codex, false).then(output(1, Stream)).then(read(1))
      .then(output(1, PermissionOpened)).then(read(1)).then(output(1, Stream))
      .then(daemonDies).then(restart).then(read(1)).then(recovered)
  run processExitedAnswerFromExecutionStartTest =
    textWithPermission
      .expect(unfinishedText(at(1)).size() == 2
        and answerFrom(at(1), at(1).cursor - 1, at(1).cursor).size() == 0)
      .then(shimDies(1)).then(cleanup(1)).then(saveAnswer(1))
      .then(daemonDies).then(restart).then(recovered).then(finishDead(1)).then(expireLog(1))
      .expect(at(1).answers.get(5) == Set(6, 8) and at(1).committed == Set(5) and safety)

  run finalReadPreservesBufferedCompletionTest =
    textWithPermission.then(connect(1)).then(enqueue(1, Answer)).then(receive(1, 2)).then(read(1))
      .then(executionEnd(1, Completed)).then(shimDies(1)).then(saveAnswer(1)).then(read(1))
      .then(cleanup(1)).then(finishDead(1))
      .expect(at(1).view.mail.get(1).answered and at(1).answers.get(5) == Set(6, 8)
        and at(1).assignment == Ok and safety)

  run doneDoesNotWaiveMessagesTest =
    openA(Claude, false).then(setRearm(1, true)).then(background(1, true)).then(read(1))
      .then(launch(2, true)).then(launch(3, true))
      .then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2)).then(done)
      .expect(not(mayEnd(1)) and s.covered == Set(2, 3) and hasClose(at(2)) and hasClose(at(3)))
      .then(finishes(1, Completed)).then(starts(1, 2)).then(finishes(1, Completed))
      .then(finishAssignment(1)).expect(at(1).assignment == Ok and held(s.debt) and safety)

  action checkUnderway: bool =
    followA(Codex, true).then(closingCheck(1)).then(receive(1, 2)).then(starts(1, 2))
  run shimDeathWithOnlyIdleCheckTest =
    checkUnderway.then(shimDies(1)).then(cleanup(1)).then(saveAnswer(1)).then(finishDead(1))
      .expect(at(1).assignment == Ok and safety)
  run shimDeathAfterCheckStartsWorkTest =
    checkUnderway.then(output(1, CheckWork)).then(read(1))
      .then(background(1, true)).then(read(1))
      .then(shimDies(1)).then(cleanup(1)).then(saveAnswer(1)).then(finishDead(1))
      .expect(at(1).assignment == AssignmentFailed and safety)
  run closingCheckRechecksBlockerTest =
    checkUnderway.then(output(1, CheckWork)).then(read(1))
      .then(background(1, true)).then(read(1)).then(finishes(1, Completed))
      .expect(not(mayEnd(1)))
      .then(background(1, false)).then(read(1)).then(finishAssignment(1))
      .expect(at(1).assignment == Ok and safety)

  run waitSuppressesPushAndRetriesTest =
    debtReady(true).then(openWait(OwedWait))
      .expect(not(mayPlan(s.debt)))
      .then(settleWait).expect(s.debt.reply == Pending and s.debt.receipt == WaitTook)
      .then(daemonDies).then(restart).then(recovered).then(retryWait(false))
      .expect(s.debt.reply == KeyConflict)
      .then(retryWait(true)).expect(s.debt.reply == WaitTook and s.debt.submissions == 0 and safety)

  run lateWaitDoesNotStealTest =
    debtReady(true).then(planDelivery).then(send(1, 2))
      .then(daemonDies).then(restart).then(recovered)
      .then(openWait(OwedWait)).then(settleWait).expect(s.debt.reply == OnItsWay and held(s.debt))
      .then(take(1)).then(act(1)).then(read(1)).then(read(1)).then(starts(1, 2))
      .expect(s.debt.delivery == Reserved).then(saved(1))
      .expect(s.debt.delivery == Consumed and s.debt.receipt == Pending and safety)

  action cutOffIn(first: bool): bool =
    shimDies(1).then(cleanup(1)).then(saveAnswer(1)).then(finishDead(1))
      .then(if (first) resolveDelivery(1, 2) else s' = s)
  run reportCutOffBeforeItIsSavedIsUnknownTest =
    debtReady(true).then(planDelivery).then(receive(1, 2)).then(starts(1, 2)).then(cutOffIn(true))
      .expect(at(1).view.mail.get(2).status == Unknown and s.debt.delivery == UnknownOnce and safety)
  run reportCutOffAfterItIsSavedArrivedTest =
    debtReady(true).then(planDelivery).then(receive(1, 2)).then(starts(1, 2)).then(saved(1))
      .then(cutOffIn(false))
      .expect(at(1).view.mail.get(2).status == Ended and s.debt.delivery == Consumed and safety)

  run nonOwedWaitAndExactAssignmentTest =
    debtReady(true).then(openWait(ReadOnly)).then(journal(4, false))
      .then(planDelivery).then(settleWait)
      .expect(s.debt.reply == Read and s.debt.resolved == 2 and held(s.debt) and safety)

  run noteDoesNotEarnDebtTest =
    debtReady(false).then(openWait(ReadOnly)).then(settleWait)
      .expect(s.debt.reply == Read and not(s.debt.owed) and not(mayPlan(s.debt)) and safety)

  action unknownReport(k: int): bool =
    receive(1, k).then(offer(1, k)).then(writeCli(1))
      .then(failedWrite(1, true)).then(read(1)).then(read(1)).then(resolveDelivery(1, k))
  run reportUnknownTwiceTest =
    debtReady(true).then(planDelivery).then(unknownReport(2))
      .expect(s.debt.delivery == UnknownOnce)
      .then(planDelivery).then(unknownReport(3))
      .expect(at(1).commands[3] == Give({ ...ordinary(Report(1)), mayJoin: false })
        and s.debt.delivery == Uncertain and s.debt.submissions == 2 and not(mayPlan(s.debt)) and safety)

  run secondUnknownReleasesParentAndStaysMarkedTest =
    debtReady(true).then(planDelivery).then(unknownReport(2))
      .then(openWait(OwedWait)).then(settleWait)
      .expect(s.debt.reply == OnItsWay and s.debt.receipt == Pending and not(mayEnd(1)))
      .then(planDelivery).then(unknownReport(3))
      .expect(mayEnd(1) and marked(s.debt) and not(mayPlan(s.debt)))
      .then(daemonDies).then(restart).then(recovered)
      .expect(mayEnd(1) and marked(s.debt))
      .then(openWait(OwedWait)).then(settleWait)
      .expect(s.debt.reply == MayHaveArrived and s.debt.receipt == Pending and not(marked(s.debt)))
      .then(finishAssignment(1)).expect(at(1).assignment == Ok and safety)

  run waitAfterIntentBeforeAnySocketByteTest =
    debtReady(true).then(planDelivery).then(daemonDies).then(restart).then(recovered)
      .then(openWait(OwedWait)).then(settleWait)
      .expect(at(1).wire == [] and s.debt.reply == OnItsWay and s.debt.receipt == Pending and safety)

  run provedNonArrivalAllowsConsumingWaitTest =
    debtReady(true).then(planDelivery).then(receive(1, 2)).then(offer(1, 2)).then(writeCli(1))
      .then(failedWrite(1, false)).then(read(1)).then(read(1)).then(resolveDelivery(1, 2))
      .then(openWait(OwedWait)).then(settleWait).then(replyWait)
      .expect(s.debt.reply == WaitTook and s.debt.submissions == 1 and safety)

  run newRequestGetsNewCheckTest =
    checkUnderway.then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 3))
      .then(finishes(1, Completed)).then(starts(1, 3)).then(finishes(1, Completed))
      .then(closingCheck(1)).then(receive(1, 4)).then(starts(1, 4)).then(finishes(1, Completed))
      .then(finishAssignment(1)).expect(at(1).assignment == Ok and safety)

  run twoRequestsBeforeFirstCheckEachGetOneTest =
    openA(Codex, true).then(enqueue(1, Give(ordinary(Request)))).then(receive(1, 2))
      .then(starts(1, 2)).then(finishes(1, Completed))
      .then(closingCheck(1)).then(receive(1, 3)).then(starts(1, 3)).then(finishes(1, Completed))
      .expect(at(1).checked == Set(1) and pendingChecks(at(1)) == Set(2))
      .then(closingCheck(1)).then(receive(1, 4)).then(starts(1, 4)).then(finishes(1, Completed))
      .then(finishAssignment(1)).expect(at(1).checked == Set(1, 2) and at(1).assignment == Ok and safety)

  run unfamiliarEventMidExecutionIsSkippedTest =
    openA(Codex, false).then(output(1, Stream)).then(futureEvent(1)).then(output(1, Stream))
      .then(executionEnd(1, Completed)).then(shimDies(1)).then(daemonDies).then(restart)
      .then(read(1)).then(read(1)).then(read(1)).then(saveAnswer(1)).then(read(1)).then(recovered)
      .then(cleanup(1)).then(finishDead(1))
      .expect(at(1).assignment == Ok and at(1).answers.get(5) == Set(6, 8) and safety)

  run cancelDoesNotRetractAnAlreadyReadyInterruptReportTest =
    followA(Claude, false).then(launch(2, true)).then(receive(2, 1)).then(starts(2, 1))
      .then(enqueue(2, Interrupt(1))).then(receive(2, 2)).then(finishes(2, Cancelled)).then(finishAssignment(2))
      .expect(reportReady(2)).then(cascade(2))
      .expect(at(2).assignment == AssignmentCancelled and reportReady(2) and safety)

  run cancellationReportWaitsForFinalAnswerTest =
    followA(Claude, false).then(launch(2, true)).then(receive(2, 1)).then(starts(2, 1))
      .then(cascade(2)).then(output(2, Stream)).then(executionEnd(2, Completed))
      .expect(at(2).assignment == AssignmentCancelled and not(reportReady(2)))
      .then(closeDeadline(2)).then(read(2)).then(saveAnswer(2)).then(read(2))
      .then(cleanup(2)).then(finishCancel).expect(not(reportReady(2)))
      .then(finishDead(2)).then(planDelivery)
      .expect(at(2).assignment == AssignmentCancelled and at(2).answers.get(5) == Set(6) and safety)

  run reportDoesNotJoinAutonomousExecutionTest =
    debtReady(true).then(planDelivery).then(receive(1, 2))
      .then(autonomous(1)).then(read(1)).expect(not(canOffer(at(1).engine, 2)))
      .then(finishes(1, Completed)).then(starts(1, 2))
      .expect(at(1).log[at(1).cursor - 1] == ExecutionStarted(2)).then(saved(1))
      .expect(s.debt.delivery == Consumed and safety)
}
