// First what happens as it should, then for each rule a short history that breaks without it.
module chat_delivery_scenarios {
  import chat_delivery.* from "./chat_delivery"
  import shim_delivery.* from "./shim_delivery"

  action begin(isSure: bool, without: Set[Rule]): bool = all {
    s' = nothingYet(Set(1), isSure, without, { texts: 6, procs: 3 })
  }
  // One of ours by its number, wherever it is.
  def text(n: int): Text = s.seen.given.filter(it => it.n == n).getOnlyElement()
  action offered(n: int): bool = all { s.seen.given.size() == n, comesIn(text(n), false) }
  // The person asked something and the turn ended by itself.
  action idle(isSure: bool, without: Set[Rule]): bool =
    begin(isSure, without).then(connects).then(prompts).then(promptBegins).then(turnEnds).then(becomesReady(1))
  action submitted(isSure: bool, without: Set[Rule]): bool =
    idle(isSure, without).then(saysReady).then(give).then(offered(1))
  action started(isSure: bool, without: Set[Rule]): bool = submitted(isSure, without).then(lineComesUp(text(1)))
  action again(n: int): bool = saysReady.then(give).then(offered(n)).then(lineComesUp(text(n)))
  val delivery: Delivery = s.now.debts.get(1).delivery

  // ---- as it should be ----

  run readyChatIsGivenItOnceTest =
    started(true, Set()).then(saves).then(saysArrived(text(1))).then(turnEnds)
      .expect(delivery == Consumed and forReady(s) == Set() and safety)

  run promptTakesItAlongTest =
    begin(false, Set()).then(connects).then(becomesReady(1)).then(prompts).then(offered(1)).then(promptBegins).then(saves)
      .then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  // The prompt went out alone, and what still comes for it is given with the next.
  run lateAnswerToAPromptIsNotThereTest =
    begin(false, Set()).then(connects).then(becomesReady(1)).then(prompts).then(waitsNoLonger).then(offered(1))
      .expect(delivery == NotSent).then(promptBegins).then(prompts).then(offered(2)).expect(text(2).marked == Set() and safety)

  run promptTakesOursBackAndAlongTest =
    submitted(false, Set()).then(prompts).expect(s.seen.back == Set(1)).then(offered(2)).then(promptBegins).then(saves)
      .then(turnEnds).then(lineComesUp(text(1)))
      .expect(s.chat.turn == NoTurn and s.seen.rows == Set((text(2), 1)) and safety)

  run daemonDiesWithOursUnderWayTest =
    started(false, Set()).then(saves).then(killDaemon).then(startDaemon).expect(delivery == Reserved)
      .then(connects).then(saysArrived(text(1))).expect(delivery == Consumed and safety)

  run newCopyFindsItTest =
    started(false, Set()).then(saves).then(reloads).then(connects).then(isAsked(text(1)))
      .expect(delivery == Consumed and safety)

  // It was there all the time, and nobody saw it. What finds it later is still believed.
  run compactedAwayIsSentAgainAndSaysSoTest =
    started(false, Set()).then(saves).then(compacts).then(reloads).then(connects).then(isAsked(text(1)))
      .expect(delivery == UnknownOnce).then(prompts).then(offered(2)).expect(text(2).marked == Set(1) and safety)

  run foundWhenItIsOpenedAgainTest =
    started(true, Set()).then(saves).then(killChat).then(seesEnds).expect(delivery == UnknownOnce)
      .then(opens(1)).then(connects).then(isAsked(text(1))).expect(delivery == Consumed and safety)

  // The prompt goes out alone, and what may be there already comes with the next.
  run promptGoesBeforeTheAnswerTest =
    started(false, Set()).then(saves).then(compacts).then(killChat).then(seesEnds).then(opens(1)).then(connects).then(prompts)
      .expect(s.coming == Set()).then(isAsked(text(1))).then(promptBegins).then(turnEnds).then(saysReady).then(give)
      .expect(text(2).marked == Set(1) and safety)

  // Pi's queued line comes up in the conversation that the person went to.
  run switchedAwayAndBackTest =
    submitted(true, Set()).then(switches).then(lineComesUp(text(1))).expect(s.chat.turn == NoTurn and delivery == NotSent)
      .then(prompts).expect(s.coming == Set()).then(promptBegins).then(turnEnds).then(switches)
      .expect(not(isReadyNow(s))).then(prompts).then(offered(2)).expect(text(2).marked == Set() and safety)

  run waitTakesItFirstTest =
    begin(true, Set()).then(connects).then(prompts).then(promptBegins).then(becomesReady(1)).then(wait).then(turnEnds)
      .then(saysReady).expect(forReady(s) == Set()).then(waitEnds(true, true)).expect(delivery == Consumed and safety)

  // ---- each rule ----

  // The next daemon doesn't know of it, so nobody is told that it arrived.
  run withoutJournalFirstTest = {
    val rule = Set(JournalFirst)
    started(false, rule).then(saves).then(turnEnds).then(killDaemon).then(startDaemon).then(connects)
      .then(again(2)).expect(not(repeatsAreMarked))
  }
  run withoutGiveOnlyFreeTest =
    started(false, Set(GiveOnlyFree)).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  run withoutMarkRepeatsTest =
    started(false, Set(MarkRepeats)).then(saves).then(compacts).then(killChat).then(seesEnds).then(opens(1)).then(connects)
      .then(isAsked(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  run withoutTwiceAtMostTest = {
    val rule = Set(TwiceAtMost)
    started(false, rule).then(saves).then(compacts).then(reloads).then(turnEnds).then(connects).then(isAsked(text(1)))
      .then(again(2)).then(saves).then(compacts).then(reloads).then(turnEnds).then(connects).then(isAsked(text(2)))
      .then(isAsked(text(1))).expect(delivery == Uncertain and safety).then(saysReady).then(give).expect(not(offeredTwiceAtMost))
  }
  run withoutEndIsUnknownTest =
    started(true, Set(EndIsUnknown)).then(killChat).expect(not(nothingStaysReserved))

  run withoutAskWhenConnectedTest =
    submitted(true, Set(AskWhenConnected)).then(reloads).expect(not(nothingStaysReserved))

  run withoutAnswerFirstTest =
    started(true, Set(AnswerFirst)).then(saves).then(killChat).then(seesEnds).then(opens(1)).then(connects).then(prompts)
      .expect(not(nothingGoesAgainTooSoon))

  // It isn't in the conversation that is shown now, but it is in its own.
  run withoutAskOnlyOfShownTest =
    started(true, Set(AskOnlyOfShown)).then(saves).then(reloads).then(switches).then(connects).then(isAsked(text(1)))
      .expect(delivery == NotSent).then(switches).then(prompts).then(offered(2)).then(promptBegins)
      .expect(not(repeatsAreMarked))

  run withoutWatchedItEndTest =
    begin(true, Set(WatchedItEnd)).then(connects).then(becomesReady(1)).then(saysReady).then(give).then(offered(1))
      .then(lineComesUp(text(1))).expect(not(nothingStartsUnwanted))

  run withoutForgetUnwantedTest =
    submitted(true, Set(ForgetUnwanted)).then(prompts).then(promptBegins).then(isStopped).then(lineComesUp(text(1)))
      .expect(not(nothingStartsUnwanted))
  run withoutForgetUnwantedInAnotherConversationTest =
    submitted(true, Set(ForgetUnwanted)).then(switches).then(lineComesUp(text(1))).expect(not(onlyWhereItWasAsked))

  // The person was quicker than the offer.
  run withoutCheckWhenItComesTest =
    idle(true, Set(CheckWhenItComes)).then(saysReady).then(give).then(switches).then(offered(1))
      .then(lineComesUp(text(1))).expect(not(onlyWhereItWasAsked))

  run withoutSavedIsArrivedTest =
    started(true, Set(SavedIsArrived)).then(saysArrived(text(1))).then(killChat).expect(not(consumedWasSaved))

  run withoutNotFoundIsUnknownTest =
    started(false, Set(NotFoundIsUnknown)).then(saves).then(compacts).then(reloads).then(connects).then(isAsked(text(1)))
      .then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))

  // The one that had it was killed after another had the conversation open too.
  run withoutLooksAfreshTest =
    started(true, Set(LooksAfresh)).then(saves).then(killChat).then(seesEnds).then(opens(1)).then(connects)
      .then(isAsked(text(1))).then(prompts).then(offered(2)).then(promptBegins).expect(not(repeatsAreMarked))
}
