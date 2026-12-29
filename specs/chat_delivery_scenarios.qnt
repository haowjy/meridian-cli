// First what happens as it should, then for each rule a short history that breaks without it.
module chat_delivery_scenarios {
  import chat_delivery.* from "./chat_delivery"
  import shim_delivery.* from "./shim_delivery"

  action begin(cli: Cli, without: Set[Rule]): bool = all {
    s' = nothingYet(Set(1), cli, without, { texts: 6, procs: 3 })
  }
  // One of ours by its number, wherever it is.
  def text(n: int): Text = s.seen.given.filter(it => it.n == n).getOnlyElement()
  action offered(n: int): bool = all { s.seen.given.size() == n, comesIn(text(n), false) }
  // The person asked something and the turn ended by itself.
  action idle(cli: Cli, without: Set[Rule]): bool =
    begin(cli, without).then(connects).then(prompts).then(promptBegins).then(turnEnds).then(becomesReady(1))
  action submitted(cli: Cli, without: Set[Rule]): bool =
    idle(cli, without).then(saysReady).then(give).then(offered(1))
  action started(cli: Cli, without: Set[Rule]): bool = submitted(cli, without).then(lineComesUp(text(1)))
  action again(n: int): bool = saysReady.then(give).then(offered(n)).then(lineComesUp(text(n)))
  val delivery: Delivery = s.now.debts.get(1).delivery

  // ---- as it should be ----

  run readyChatIsGivenItOnceTest =
    started(Pi, Set()).then(saves).then(saysArrived(text(1))).then(turnEnds)
      .expect(delivery == Consumed and forReady(s) == Set() and safety)

  run promptTakesItAlongTest =
    begin(Claude, Set()).then(connects).then(becomesReady(1)).then(prompts).then(offered(1)).then(promptBegins).then(saves)
      .then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  // The prompt went out alone, and what still comes for it is given with the next.
  run lateAnswerToAPromptIsNotThereTest =
    begin(Claude, Set()).then(connects).then(becomesReady(1)).then(prompts).then(waitsNoLonger).then(offered(1))
      .expect(delivery == NotSent).then(promptBegins).then(prompts).then(offered(2)).expect(text(2).marked == Set() and safety)

  run promptTakesOursBackAndAlongTest =
    submitted(Claude, Set()).then(prompts).expect(s.seen.back == Set(1)).then(offered(2)).then(promptBegins).then(saves)
      .then(turnEnds).then(lineComesUp(text(1)))
      .expect(s.chat.turn == NoTurn and s.seen.rows == Set((text(2), 1)) and safety)

  run daemonDiesWithOursUnderWayTest =
    started(Claude, Set()).then(saves).then(killDaemon).then(startDaemon).expect(delivery == Reserved)
      .then(connects).then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  run newCopyFindsItTest =
    started(Claude, Set()).then(saves).then(reloads).then(connects).then(isAsked(text(1)))
      .expect(delivery == Consumed and safety)

  // It was there all the time, and nobody saw it. What finds it later is still believed.
  run compactedAwayIsSentAgainAndSaysSoTest =
    started(Claude, Set()).then(saves).then(compacts).then(reloads).then(connects).then(isAsked(text(1)))
      .expect(delivery == UnknownOnce).then(prompts).then(offered(2)).expect(text(2).marked == Set(1) and safety)

  run foundWhenItIsOpenedAgainTest =
    started(Pi, Set()).then(saves).then(killChat).then(seesEnds).expect(delivery == UnknownOnce)
      .then(opens(1)).then(connects).then(isAsked(text(1))).expect(delivery == Consumed and safety)

  // The prompt goes out alone, and what may be there already comes with the next.
  run promptGoesBeforeTheAnswerTest =
    started(Claude, Set()).then(saves).then(compacts).then(killChat).then(seesEnds).then(opens(1)).then(connects).then(prompts)
      .expect(s.coming == Set()).then(isAsked(text(1))).then(promptBegins).then(turnEnds).then(saysReady).then(give)
      .expect(text(2).marked == Set(1) and safety)

  // Pi's queued line comes up in the conversation that the person went to.
  run switchedAwayAndBackTest =
    submitted(Pi, Set()).then(switches).then(lineComesUp(text(1))).expect(s.chat.turn == NoTurn and delivery == NotSent)
      .then(prompts).expect(s.coming == Set()).then(promptBegins).then(turnEnds).then(switches)
      .expect(not(isReadyNow(s))).then(prompts).then(offered(2)).expect(text(2).marked == Set() and safety)

  run waitTakesItFirstTest =
    begin(Pi, Set()).then(connects).then(prompts).then(promptBegins).then(becomesReady(1)).then(wait).then(turnEnds)
      .then(saysReady).expect(forReady(s) == Set()).then(waitEnds(true, true)).expect(delivery == Consumed and safety)

  // ---- each rule ----

  // The next daemon doesn't know of it, so nobody is told that it arrived.
  run withoutJournalFirstTest = {
    val rule = Set(JournalFirst)
    started(Claude, rule).then(saves).then(turnEnds).then(killDaemon).then(startDaemon).then(connects)
      .then(again(2)).expect(not(repeatsAreMarked))
  }
  run withoutGiveOnlyFreeTest =
    started(Claude, Set(GiveOnlyFree)).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  run withoutMarkRepeatsTest =
    started(Claude, Set(MarkRepeats)).then(saves).then(compacts).then(killChat).then(seesEnds).then(opens(1)).then(connects)
      .then(isAsked(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  run withoutTwiceAtMostTest = {
    val rule = Set(TwiceAtMost)
    started(Claude, rule).then(saves).then(compacts).then(reloads).then(turnEnds).then(connects).then(isAsked(text(1)))
      .then(again(2)).then(saves).then(compacts).then(reloads).then(turnEnds).then(connects).then(isAsked(text(2)))
      .then(isAsked(text(1))).expect(delivery == Uncertain and safety).then(saysReady).then(give).expect(not(offeredTwiceAtMost))
  }
  run withoutEndIsUnknownTest =
    started(Pi, Set(EndIsUnknown)).then(killChat).expect(not(nothingStaysReserved))

  run withoutAskWhenConnectedTest =
    submitted(Pi, Set(AskWhenConnected)).then(reloads).expect(not(nothingStaysReserved))

  run withoutAnswerFirstTest =
    started(Pi, Set(AnswerFirst)).then(saves).then(killChat).then(seesEnds).then(opens(1)).then(connects).then(prompts)
      .expect(not(nothingGoesAgainTooSoon))

  // It isn't in the conversation that is shown now, but it is in its own.
  run withoutAskOnlyOfShownTest =
    started(Pi, Set(AskOnlyOfShown)).then(saves).then(reloads).then(switches).then(connects).then(isAsked(text(1)))
      .expect(delivery == NotSent).then(switches).then(prompts).then(offered(2)).then(promptBegins)
      .expect(not(repeatsAreMarked))

  run withoutWatchedItEndTest =
    begin(Pi, Set(WatchedItEnd)).then(connects).then(becomesReady(1)).then(saysReady).then(give).then(offered(1))
      .then(lineComesUp(text(1))).expect(not(nothingStartsUnwanted))

  run withoutForgetUnwantedTest =
    submitted(Pi, Set(ForgetUnwanted)).then(prompts).then(promptBegins).then(isStopped).then(lineComesUp(text(1)))
      .expect(not(nothingStartsUnwanted))
  run withoutForgetUnwantedInAnotherConversationTest =
    submitted(Pi, Set(ForgetUnwanted)).then(switches).then(lineComesUp(text(1))).expect(not(onlyWhereItWasAsked))

  // The person was quicker than the offer.
  run withoutCheckWhenItComesTest =
    idle(Pi, Set(CheckWhenItComes)).then(saysReady).then(give).then(switches).then(offered(1))
      .then(lineComesUp(text(1))).expect(not(onlyWhereItWasAsked))

  run withoutSavedIsArrivedTest =
    started(Pi, Set(SavedIsArrived)).then(saysArrived(text(1))).then(killChat).expect(not(consumedWasSaved))

  run withoutNotFoundIsUnknownTest =
    started(Claude, Set(NotFoundIsUnknown)).then(saves).then(compacts).then(reloads).then(connects).then(isAsked(text(1)))
      .then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  // The one that had it was killed after another had the conversation open too.
  run withoutLooksAfreshTest =
    started(Pi, Set(LooksAfresh)).then(saves).then(killChat).then(seesEnds).then(opens(1)).then(connects)
      .then(isAsked(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  // ---- Codex: as it should be ----

  // The request is out, and its server has begun the turn.
  action asked1(without: Set[Rule]): bool = idle(Codex, without).then(saysReady).then(give).then(offered(1))
  action begun(without: Set[Rule]): bool = asked1(without).then(takesIn(text(1)))

  run codexIsGivenItOnceTest =
    begun(Set()).then(showsItem(text(1))).expect(arrivals(s) == Set()).then(saves).then(saysArrived(text(1))).then(turnEnds)
      .expect(delivery == Consumed and safety)

  run codexRefusesOursBesideAnotherTurnTest =
    asked1(Set()).then(beginsByItself).then(takesIn(text(1))).expect(delivery == NotSent and s.chat.fresh == Set() and safety)

  // Its file couldn't be written until a later turn. The report counts as on its way until then.
  run codexSavesLaterTest =
    begun(Set()).then(showsItem(text(1))).then(turnEnds).expect(notThere(s) == Set() and delivery == Reserved)
      .then(prompts).expect(s.coming == Set()).then(promptBegins).then(saves).then(saysArrived(text(1)))
      .expect(delivery == Consumed and safety)

  // It was shown, and never saved.
  run codexEndsBeforeItSavesTest =
    begun(Set()).then(showsItem(text(1))).then(killChat).expect(delivery == UnknownOnce).then(opens(1)).then(connects)
      .then(isAsked(text(1))).expect(delivery == UnknownOnce).then(prompts).then(offered(2)).then(promptBegins)
      .expect(text(2).marked == Set(1) and safety)

  run codexDropsAPromptTest =
    begin(Codex, Set()).then(connects).then(becomesReady(1)).then(prompts).then(offered(1)).then(isDropped)
      .expect(delivery == Reserved and not(isReadyNow(s))).then(saves).then(saysNotThere(text(1)))
      .expect(delivery == NotSent and safety)

  // Nobody has said what became of the request, and Codex may still act on it.
  run codexOwesAReplyTest =
    asked1(Set()).then(missesReply(text(1))).then(beginsByItself).then(turnEnds).expect(notThere(s) == Set())
      .then(takesIn(text(1))).then(saves).then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  // The daemon dies before the chat gets it. The person goes on elsewhere, and somebody opens the conversation in another chat.
  run codexAnswersForWhatItNeverGotTest =
    idle(Codex, Set()).then(saysReady).then(give).then(killDaemon).then(switches).then(startDaemon).then(otherOpens)
      .expect(delivery == Reserved and forPrompt(s) == Set()).then(connects).then(isAsked(text(1))).expect(delivery == NotSent)
      .then(otherPrompts).expect(delivery == Consumed and text(2).marked == Set() and safety)

  // The server saves while the daemon is about to end it.
  run codexSavesAfterItsShimTest =
    begun(Set()).then(shimDies).then(saves).then(killChat).then(seesEnds).then(opens(1)).then(connects)
      .then(isAsked(text(1))).expect(delivery == Consumed and safety)

  // ---- Codex: each rule ----

  run withoutStartsOnlyAloneTest =
    asked1(Set(StartsOnlyAlone)).then(beginsByItself).then(takesIn(text(1))).expect(not(nothingJoinsAnothersTurn))

  // The item is no proof either.
  run withoutSavedIsArrivedInCodexTest =
    begun(Set(SavedIsArrived)).then(showsItem(text(1))).then(saysArrived(text(1))).then(killChat).expect(not(consumedWasSaved))

  run withoutEndIsInTheFileTest =
    begun(Set(EndIsInTheFile)).then(showsItem(text(1))).then(turnEnds).then(saysNotThere(text(1))).then(prompts)
      .then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked) and not(shownIsMarked))

  run withoutNoReplyIsNoProofTest =
    asked1(Set(NoReplyIsNoProof)).then(missesReply(text(1))).then(beginsByItself).then(turnEnds).then(saysNotThere(text(1)))
      .then(takesIn(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  // The client that saw it be shown is gone too.
  run withoutNotFoundIsUnknownInCodexTest =
    begun(Set(NotFoundIsUnknown)).then(showsItem(text(1))).then(shimDies).then(killChat).then(seesEnds).then(opens(1))
      .then(connects).then(isAsked(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(shownIsMarked))

  // An Esc before the prompt was taken in.
  run withoutTakenInOpensTest =
    begin(Codex, Set(TakenInOpens)).then(connects).then(becomesReady(1)).then(prompts).then(waitsNoLonger).then(isDropped)
      .then(saysReady).then(comesIn(text(1), false)).then(give).then(offered(2)).expect(not(nothingStartsUnwanted))

  run withoutAsksAboutAllOfItsOwnTest =
    idle(Codex, Set(AsksAboutAllOfItsOwn)).then(saysReady).then(give).then(killDaemon).then(switches).then(startDaemon)
      .then(connects).expect(not(nothingStaysReservedElsewhere))

  // It was sent into a turn that then failed or was stopped, or while another conversation was shown. Codex's TUI sends it again.
  action sentIntoATurn(without: Set[Rule]): bool =
    begin(Codex, without).then(connects).then(prompts).then(promptBegins).then(prompts)
  action itsTurnEnds: bool = promptBegins.then(turnEnds).then(becomesReady(1))
  run oldPromptOpensNothingTest = sentIntoATurn(Set()).then(isStopped).then(itsTurnEnds).expect(not(isReadyNow(s)) and safety)
  run oldPromptOpensNothingInAnotherConversationTest =
    sentIntoATurn(Set()).then(switches).then(itsTurnEnds).expect(not(isReadyNow(s)) and safety)
  run withoutOldPromptOpensNothingTest =
    sentIntoATurn(Set(OldPromptOpensNothing)).then(isStopped).then(itsTurnEnds).then(saysReady).then(give).then(offered(1))
      .expect(not(nothingStartsUnwanted))

  // Codex took it in all the same.
  action failed(without: Set[Rule]): bool =
    begun(without).then(errsUnclearly(text(1))).then(saves).then(turnEnds)
  action comesAgain: bool = prompts.then(offered(2)).then(promptBegins)
  run codexFailsUnclearlyTest = failed(Set()).then(isAsked(text(1))).then(comesAgain).expect(text(2).marked == Set(1) and safety)
  run withoutUnclearIsUnknownTest = failed(Set(UnclearIsUnknown)).then(comesAgain).expect(not(repeatsAreMarked))

  // The last look couldn't read the file, or the server wasn't ended and saves after it.
  run withoutAbsentOnlyForSureTest =
    begun(Set(AbsentOnlyForSure)).then(saves).then(dies(false)).then(opens(1)).then(connects).then(prompts).then(offered(2))
      .then(promptBegins).expect(not(repeatsAreMarked))
  run withoutAbsentOnlyForSureOfTheEndTest =
    begun(Set(AbsentOnlyForSure)).then(shimDies).then(saves).then(killChat).then(opens(1)).then(connects).then(prompts)
      .then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  // ---- OpenCode: as it should be ----

  action allowed(without: Set[Rule]): bool = idle(OpenCode, without).then(saysReady).then(give).then(offered(1)).then(asksForRoom(text(1)))
  action posted(without: Set[Rule]): bool = allowed(without).then(posts(text(1)))
  action itBegins: bool = savesPost(text(1)).then(beginsPost(text(1)))

  run opencodeIsGivenItOnceTest =
    posted(Set()).then(savesPost(text(1))).expect(arrivals(s) == Set()).then(beginsPost(text(1))).then(saysArrived(text(1)))
      .then(turnEnds).expect(delivery == Consumed and safety)

  run opencodeTakesItAlongTest =
    begin(OpenCode, Set()).then(connects).then(becomesReady(1)).then(prompts).then(offered(1)).then(asksForRoom(text(1)))
      .then(posts(text(1))).then(savesPost(text(1))).then(saysArrived(text(1))).expect(s.chat.prompt == Waits)
      .then(goesOnWithIt(text(1))).then(promptBegins).expect(delivery == Consumed and s.chat.inbox == Set() and safety)

  // The person's prompt comes between the question and the post, and takes the report along.
  run opencodeLetsThePersonGoFirstTest =
    allowed(Set()).then(prompts).expect(s.seen.back == Set(1) and text(2).along and text(2).marked == Set() and safety)

  run opencodeHoldsAPromptTest =
    posted(Set()).then(prompts).expect(isShut(s)).then(itBegins).expect(not(isShut(s))).then(promptBegins).expect(safety)

  // Nobody sees such a turn in time, and the report is read in it.
  run opencodeBeginsBesideItsOwnTest =
    allowed(Set()).then(beginsByItself).then(posts(text(1))).then(itBegins).expect(s.chat.turn == ByItself)
      .then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  // It is saved, its connection breaks, and only then its turn begins. From then on reports only go along with prompts.
  run opencodeBeginsItsTurnLateTest =
    posted(Set()).then(savesPost(text(1))).then(missesReply(text(1))).then(looksFor(text(1))).expect(delivery == Consumed)
      .then(prompts).then(promptBegins).then(turnEnds).expect(not(isReadyNow(s)) and safety)

  run opencodeSavesWhatNobodyFoundTest =
    posted(Set()).then(missesReply(text(1))).then(looksFor(text(1))).then(itBegins).then(turnEnds)
      .then(isAsked(text(1))).then(prompts).then(offered(2))
      .expect(text(2).marked == Set(1) and safety)

  // Answered, and undone before the daemon's successor asks.
  run opencodeUndoesItTest =
    posted(Set()).then(itBegins).then(turnEnds).then(killChat).then(compacts).then(seesEnds).then(opens(1)).then(connects)
      .then(isAsked(text(1))).then(prompts).then(offered(2)).expect(text(2).marked == Set(1) and safety)

  // Its answer is lost, and it begins no turn. So the next report still comes by itself.
  run opencodeOwesAnAnswerForWhatWentAlongTest =
    begin(OpenCode, Set()).then(connects).then(becomesReady(1)).then(prompts).then(offered(1)).then(asksForRoom(text(1)))
      .then(posts(text(1))).then(missesReply(text(1))).then(waitsNoLonger).then(promptBegins).then(savesPost(text(1)))
      .then(looksFor(text(1))).expect(delivery == Consumed).then(turnEnds).expect(isReadyNow(s) and safety)

  // A prompt waits for the daemon's answer in a turn that runs, and an Esc comes behind it.
  action stoppedWhileHeld(without: Set[Rule]): bool =
    begin(OpenCode, without).then(connects).then(prompts).then(promptBegins).then(becomesReady(1)).then(prompts)
      .expect(s.chat.prompt == Waits).then(isStopped).then(offered(1))
  run opencodeStopsAPromptThatIsHeldTest =
    stoppedWhileHeld(Set()).expect(delivery == NotSent).then(promptBegins).then(turnEnds)
      .expect(not(isReadyNow(s)) and safety)

  // ---- OpenCode: each rule ----

  run withoutLaterEndsTheHoldTest =
    stoppedWhileHeld(Set(LaterEndsTheHold)).then(asksForRoom(text(1))).then(posts(text(1)))
      .expect(not(nothingStartsUnwanted))

  run withoutGateKeepsApartTest =
    allowed(Set(GateKeepsApart)).then(prompts).then(promptBegins).then(posts(text(1))).then(itBegins)
      .expect(not(nothingJoinsAnothersTurn))
  run withoutGateKeepsApartOnceItIsSentTest =
    posted(Set(GateKeepsApart)).then(prompts).then(promptBegins).then(itBegins).expect(not(nothingJoinsAnothersTurn))

  run withoutNoReplyIsNoProofInOpenCodeTest =
    posted(Set(NoReplyIsNoProof)).then(missesReply(text(1))).then(looksFor(text(1))).then(itBegins).then(turnEnds)
      .then(prompts).then(offered(2)).then(asksForRoom(text(2))).then(posts(text(2))).then(savesPost(text(2)))
      .expect(not(repeatsAreMarked))

  // ---- agy: as it should be ----

  action woken(without: Set[Rule]): bool = submitted(Agy, without).then(messageComesUp(text(1)))

  run agyIsGivenItOnceTest =
    woken(Set()).expect(arrivals(s) == Set()).then(saves).then(saysArrived(text(1))).then(turnEnds)
      .expect(delivery == Consumed and isReadyNow(s) and safety)

  run agyTakesItAlongTest =
    begin(Agy, Set()).then(connects).then(becomesReady(1)).then(prompts).then(offered(1)).then(promptBegins).then(saves)
      .then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  // Theirs is the turn that takes it. The message still begins one, and there is nothing in it.
  run agysPersonIsQuickerThanTheMessageTest =
    submitted(Agy, Set()).then(prompts).expect(s.coming == Set() and s.client.put == Set(text(1))).then(promptBegins).then(saves)
      .then(saysArrived(text(1))).then(turnEnds).then(messageComesUp(text(1)))
      .expect(s.chat.turn == Ours and s.chat.fresh == Set() and delivery == Consumed and safety)

  // It waited no longer for its hook. That would be the same the next time, so the report waits for the person.
  run agyDoesntTakeItTest =
    woken(Set()).then(isIgnored(text(1))).expect(notThere(s) == Set()).then(saves).then(turnEnds).then(saysNotThere(text(1)))
      .expect(delivery == NotSent and not(isReadyNow(s))).then(prompts).then(offered(2)).then(promptBegins)
      .expect(text(2).marked == Set() and safety)

  run agyLeavesTheMessageUnreadTest =
    submitted(Agy, Set()).then(givesUp).expect(delivery == NotSent and not(isReadyNow(s))).then(messageComesUp(text(1)))
      .expect(s.chat.fresh == Set() and safety)

  // The person's prompt was quicker and its turn has failed. The message begins the next one before or after anybody has looked.
  action failedBefore(without: Set[Rule]): bool =
    submitted(Agy, without).then(prompts).then(promptBegins).then(saves).then(compacts).then(looksFor(text(1))).then(isStopped)
  run agysFailedTurnCountsBehindTheNextTest =
    failedBefore(Set()).then(messageComesUp(text(1))).then(turnEnds)
      .expect(delivery == UnknownOnce and not(isReadyNow(s)) and safety)
  run agysFailedTurnCountsBeforeTheNextTest =
    failedBefore(Set()).then(looksAtTurns).then(messageComesUp(text(1))).then(turnEnds)
      .expect(delivery == UnknownOnce and not(isReadyNow(s)) and safety)

  // The turn goes on where nobody sees it.
  run agySavesItInTheOneThatWasLeftTest =
    woken(Set()).then(switches).then(saves).expect(s.chat.shown == 2).then(saysArrived(text(1))).expect(delivery == Consumed and safety)
  run agysMessageComesToTheOneThatWasLeftTest =
    submitted(Agy, Set()).then(switches).expect(delivery == NotSent).then(messageComesUp(text(1)))
      .expect(s.chat.turn == NoTurn and s.chat.fresh == Set() and safety)

  run agySumsItUpTest =
    woken(Set()).then(saves).then(compacts).expect(arrivals(s) == Set()).then(looksFor(text(1))).then(turnEnds)
      .expect(delivery == UnknownOnce).then(isAsked(text(1))).then(saysReady).then(give)
      .expect(text(2).marked == Set(1) and safety)

  // The next one that opens the conversation finds it.
  run agyGoesOnWithoutItsClientTest =
    woken(Set()).then(shimDies).then(saves).then(killChat).then(seesEnds).then(opens(1)).then(connects).then(isAsked(text(1)))
      .expect(delivery == Consumed and safety)
  run agyIsKilledBeforeItSavesTest =
    woken(Set()).then(killChat).expect(delivery == NotSent).then(opens(1)).then(connects).then(prompts).then(offered(2))
      .then(promptBegins).expect(text(2).marked == Set() and safety)

  // ---- agy: each rule ----

  run withoutSavedIsArrivedInAgyTest = woken(Set(SavedIsArrived)).then(saysArrived(text(1))).expect(not(consumedWasSaved))

  run withoutEveryEndCountsTest =
    failedBefore(Set(EveryEndCounts)).then(messageComesUp(text(1))).then(turnEnds).then(isAsked(text(1))).then(saysReady)
      .then(give).then(offered(2)).then(messageComesUp(text(2))).expect(not(nothingStartsUnwanted))

  // It isn't saved yet.
  run withoutEndIsInTheFileInAgyTest =
    woken(Set(EndIsInTheFile)).then(saysNotThere(text(1))).then(saves).then(turnEnds).then(prompts).then(offered(2))
      .then(promptBegins).expect(not(repeatsAreMarked))

  run withoutForgetUnwantedInAgyTest =
    submitted(Agy, Set(ForgetUnwanted)).then(switches).then(prompts).expect(not(onlyWhereItWasAsked))

  run withoutNotFoundIsUnknownInAgyTest =
    woken(Set(NotFoundIsUnknown)).then(saves).then(compacts).then(shimDies).then(killChat).then(seesEnds).then(opens(1))
      .then(connects).then(isAsked(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))
}
