// Reports for a person's chat: the daemon's journal, the client inside the CLI, and what the CLI does with a text.
// Conversation 1 asked for the work. The person can have another one shown, reload the client, or kill anything.
module chat_delivery {
  import shim_delivery.* from "./shim_delivery"

  // What holds the design together. A scenario leaves one out and shows what breaks.
  type Rule =
    // The daemon's.
    | JournalFirst | GiveOnlyFree | MarkRepeats | TwiceAtMost | EndIsUnknown | AskWhenConnected | AskOnlyOfShown
    | AnswerFirst
    // The client's.
    | WatchedItEnd | ForgetUnwanted | CheckWhenItComes | SavedIsArrived | NotFoundIsUnknown | LooksAfresh

  // Of one offer, or of the answer to a `spawn wait`. `marked`: those that it says may have arrived before.
  type Text = { n: int, reports: Set[int], marked: Set[int], along: bool, proc: int }
  type Made = { text: Text, isOpen: bool } // no longer open: nobody could tell, and the next client is asked once more
  type Journal = { debts: Debts, made: Set[Made] }
  type Turn = NoTurn | Theirs | Ours
  // `Waits`: held up until the daemon has answered, for a moment at most.
  type Prompt = NoPrompt | Waits | Queued
  type Chat = { runs: bool, proc: int, shown: int, turn: Turn, prompt: Prompt,
    queue: Set[Text], // submitted lines, which carry no text
    fresh: Set[(Text, int)] } // put into a conversation and not saved yet
  // The memory of one copy of the client. `held`: the texts that no conversation has yet.
  type Client = { mayStart: bool, held: Set[Text], put: Set[Text] }
  // What nobody in here knows. `back`: said not to have arrived. `quiet`: nothing of ours may start a turn.
  type Seen = { rows: Set[(Text, int)], hidden: Set[int], back: Set[int], given: Set[Text], quiet: bool, wronged: bool,
    hasty: bool } // given again while the client could still say that it had arrived
  type State = {
    up: bool, connected: bool, ready: bool, now: Journal, disk: Journal, isReady: Set[int],
    chat: Chat, client: Client, coming: Set[Text], waits: Set[Text], seen: Seen,
    said: Set[int], // the offers that this client was asked about, since it is connected and shows this conversation
    isSure: bool, // whether a row that isn't found was never there: Pi's session yes, Claude's no
    without: Set[Rule], most: { texts: int, procs: int } // of the search, not of the design
  }
  var s: State

  pure def keeps(t: State, rule: Rule): bool = not(t.without.contains(rule))
  pure def record(t: State, j: Journal): State = { ...t, now: j, disk: j }
  pure def withClient(t: State, f: Client => Client): State = { ...t, client: f(t.client) }
  pure def withChat(t: State, f: Chat => Chat): State = { ...t, chat: f(t.chat) }
  pure def note(t: State, f: Seen => Seen): State = { ...t, seen: f(t.seen) }
  pure val newCopy: Client = { mayStart: false, held: Set(), put: Set() }

  // ---- the daemon ----

  pure def intend(t: State, which: Set[int], along: bool, by: Delivery): (State, Text) = {
    val text = { n: t.seen.given.size() + 1, reports: which, along: along, proc: t.chat.proc,
      marked: if (keeps(t, MarkRepeats)) which.filter(i => mayHaveArrived(t.now.debts.get(i))) else Set() }
    val j = { debts: t.now.debts.reserve(which, by), made: t.now.made.union(Set({ text: text, isOpen: true })) }
    val written = if (keeps(t, JournalFirst)) record(t, j) else { ...t, now: j }
    (note(written, x => { ...x, given: x.given.union(Set(text)) }), text)
  }
  // What is said of one that is settled changes nothing, unless nobody could tell before.
  pure def settled(t: State, n: int, fate: Fate): State = {
    val its = t.now.made.filter(m => m.text.n == n)
    val others = t.now.made.exclude(its)
    its.fold(t, (u, m) => {
      val counts = m.isOpen or fate == Arrived
      val debts = if (counts) u.now.debts.settle(m.text.reports, fate)
        else if (fate == NotArrived) u.now.debts.change(m.text.reports, notLost) else u.now.debts
      val left = if (m.isOpen and fate == Lost) Set({ ...m, isOpen: false }) else Set()
      val said = if (fate == NotArrived) note(u, x => { ...x, back: x.back.union(Set(n)) }) else u
      record(said, { debts: debts, made: others.union(left) })
    })
  }
  // An answer that is lost on the way is said again, or asked for.
  pure def say(t: State, n: int, fate: Fate): State = if (t.up and t.connected) settled(t, n, fate) else t
  pure def sayNone(t: State, texts: Set[Text]): State = texts.fold(t, (u, it) => say(u, it.n, NotArrived))
  // A clock may not settle an offer, but the end of its process does.
  pure def isLost(t: State, m: Made): bool =
    m.isOpen and not(t.waits.contains(m.text)) and (not(t.chat.runs) or m.text.proc != t.chat.proc)
  pure def seeEnds(t: State): State =
    if (not(keeps(t, EndIsUnknown))) t
    else t.now.made.filter(m => isLost(t, m)).fold(t, (u, m) => settled(u, m.text.n, Lost))

  // The reports of which the client is still to say whether they arrived. A wait gets them all the same.
  pure def inQuestion(t: State): Set[int] = asked(t).map(it => it.reports).flatten()
  pure def mayGo(t: State): Set[int] =
    if (keeps(t, AnswerFirst)) t.isReady.exclude(inQuestion(t)) else t.isReady
  pure def offer(t: State, which: Set[int], along: bool): (State, Text) =
    intend(note(t, x => { ...x, hasty: x.hasty or which.intersect(inQuestion(t)) != Set() }), which, along, Reserved)

  // All that are ready. `due` also waits for the rest of them, which only puts it off.
  pure def forReady(t: State): Set[int] =
    if (keeps(t, TwiceAtMost)) due(t.now.debts, mayGo(t), mayGo(t))
    else if (t.now.debts.those(open) != Set()) Set() else t.now.debts.those(free).intersect(mayGo(t))
  pure def forPrompt(t: State): Set[int] =
    t.now.debts.those(d => keepsOpen(d) and (free(d) or not(keeps(t, GiveOnlyFree)))).intersect(mayGo(t))

  action becomesReady(i: int): bool = all { not(s.isReady.contains(i)), s' = { ...s, isReady: s.isReady.union(Set(i)) } }
  action give = all {
    s.up, s.connected, s.ready, s.chat.shown == 1, s.seen.given.size() < s.most.texts, forReady(s) != Set(),
    val made = offer({ ...s, ready: false }, forReady(s), false)
    s' = { ...made._1, coming: s.coming.union(Set(made._2)) }
  }
  action seesEnds = all { s.up, s.now.made.exists(m => isLost(s, m)), s' = seeEnds(s) }
  action killDaemon = all {
    s.up, s' = { ...s, up: false, connected: false, ready: false, coming: Set(), waits: Set() }
  }
  // What a wait had been answered with has nobody left who would confirm it.
  action startDaemon = all {
    not(s.up),
    val back = { ...s, up: true, now: s.disk }
    s' = back.now.made.filter(m => m.isOpen and m.text.proc == 0).fold(back, (u, m) => settled(u, m.text.n, Lost))
  }

  // ---- `spawn wait`, run by the agent in the conversation ----

  action wait = all {
    val which = s.now.debts.those(free).intersect(s.isReady)
    all {
      s.up, s.chat.runs, s.chat.shown == 1, s.chat.turn != NoTurn, s.waits == Set(), which != Set(),
      s.seen.given.size() < s.most.texts,
      val made = intend({ ...s, chat: { ...s.chat, proc: 0 } }, which, false, Given)
      s' = { ...made._1, chat: s.chat, waits: Set(made._2) }
    }
  }
  action waitEnds(isPrinted: bool, isKnown: bool): bool = all {
    s.up, s.waits != Set(), isKnown implies isPrinted,
    val it = s.waits.getOnlyElement()
    val seen = if (isPrinted) note(s, x => { ...x, rows: x.rows.union(Set((it, 1))) }) else s
    s' = settled({ ...seen, waits: Set() }, it.n, if (isKnown) Arrived else Lost)
  }

  // ---- the client ----

  // Texts that nobody wants any more, or not there. The lines may still come up, with nothing in them.
  pure def forget(t: State, texts: Set[Text]): State =
    if (not(keeps(t, ForgetUnwanted))) t
    else sayNone(withClient(t, c => { ...c, held: c.held.exclude(texts) }), texts)
  pure def isReadyNow(t: State): bool = and {
    t.chat.runs, t.client.mayStart or not(keeps(t, WatchedItEnd)), t.chat.turn == NoTurn, t.chat.prompt == NoPrompt,
    t.client.held == Set()
  }
  action saysReady = all { s.up, s.connected, not(s.ready), isReadyNow(s), s' = { ...s, ready: true } }
  // Whoever has the box in use answers the same as one that isn't ready any more.
  pure def comes(t: State, it: Text, isBusy: bool): State = {
    val isWanted = if (it.along) t.chat.prompt == Waits else isReadyNow(t) and not(isBusy)
    val here = { ...t, coming: t.coming.exclude(Set(it)) }
    if ((isWanted and t.chat.shown == 1) or not(keeps(t, CheckWhenItComes)))
      withChat(withClient(here, c => { ...c, held: c.held.union(Set(it)) }), c =>
        { ...c, queue: c.queue.union(Set(it)), prompt: if (it.along and isWanted) Queued else c.prompt })
    else say(here, it.n, NotArrived)
  }
  action comesIn(it: Text, isBusy: bool): bool = all { s.coming.contains(it), s' = comes(s, it, isBusy) }

  pure def isSaved(t: State, it: Text): bool = t.seen.rows.exists(r => r._1 == it)
  pure def arrivals(t: State): Set[Text] = t.client.put.filter(it => isSaved(t, it) or not(keeps(t, SavedIsArrived)))
  action saysArrived(it: Text): bool = all {
    s.up, s.connected, arrivals(s).contains(it),
    s' = say(withClient(s, c => { ...c, put: c.put.exclude(Set(it)) }), it.n, Arrived)
  }
  // Those that this copy knows nothing of. It looks for them in the conversation that is shown.
  pure def asked(t: State): Set[Text] = {
    val known = t.client.held.union(t.client.put).union(t.coming).union(t.waits)
    val made = t.now.made.filter(m => (not(m.isOpen) or m.text.proc == t.chat.proc) and m.text.proc != 0)
    if (keeps(t, AskWhenConnected) and (t.chat.shown == 1 or not(keeps(t, AskOnlyOfShown))))
      made.map(m => m.text).exclude(known).filter(it => not(t.said.contains(it.n)))
    else Set()
  }
  // What another process saved may have come after this one had loaded the conversation.
  pure def look(t: State, it: Text): State = {
    val isInView = keeps(t, LooksAfresh) or it.proc == t.chat.proc
    val isFound = isInView and t.seen.rows.contains((it, t.chat.shown)) and not(t.seen.hidden.contains(it.n))
    say(t, it.n, if (isFound) Arrived else if (t.isSure or not(keeps(t, NotFoundIsUnknown))) NotArrived else Lost)
  }
  action isAsked(it: Text): bool = all {
    s.up, s.connected, asked(s).contains(it), s' = look({ ...s, said: s.said.union(Set(it.n)) }, it)
  }
  action connects = all { s.up, s.chat.runs, not(s.connected), s' = { ...s, connected: true, said: Set() } }
  action losesConnection = all { s.connected, s' = { ...s, connected: false, ready: false, coming: Set() } }

  // ---- the person and the CLI ----

  // It takes along what is there. Ours that hasn't begun is taken back first.
  pure def pressed(t: State): State = {
    val alone = note(withClient(forget(t, t.client.held), c => { ...c, mayStart: false }), x => { ...x, quiet: false })
    val quiet = { ...alone, ready: false }
    val which = if (t.up and t.connected and t.chat.shown == 1 and t.seen.given.size() < t.most.texts) forPrompt(quiet) else Set()
    if (which == Set()) withChat(quiet, c => { ...c, prompt: Queued })
    else {
      val made = offer(quiet, which, true)
      withChat({ ...made._1, coming: t.coming.union(Set(made._2)) }, c => { ...c, prompt: Waits })
    }
  }
  action prompts = all { s.chat.runs, s.chat.prompt == NoPrompt, s' = pressed(s) }
  action waitsNoLonger = all { s.chat.prompt == Waits, s' = withChat(s, c => { ...c, prompt: Queued }) }
  action pullsBack = all {
    s.chat.prompt == Queued,
    s' = withChat(forget(s, s.client.held.filter(it => it.along)), c =>
      { ...c, prompt: NoPrompt, queue: c.queue.filter(it => not(it.along)) })
  }
  // The hook in which a row is stored. Where this copy doesn't have the text, the line stays without.
  pure def putIn(t: State, lines: Set[Text]): State = {
    val texts = lines.intersect(t.client.held)
    withChat(withClient(t, c => { ...c, held: c.held.exclude(texts), put: c.put.union(texts) }), c =>
      { ...c, queue: c.queue.exclude(lines), fresh: c.fresh.union(texts.map(it => (it, c.shown))) })
  }
  action promptBegins = all {
    s.chat.prompt == Queued,
    // It may have been sent before what stopped the turn before it.
    val begun = note(putIn(s, s.chat.queue.filter(it => it.along)), x => { ...x, quiet: false })
    s' = withChat(begun, c => { ...c, prompt: NoPrompt, turn: Theirs })
  }
  action lineComesUp(it: Text): bool = all {
    s.chat.queue.contains(it), not(it.along), s.chat.turn == NoTurn,
    s' = if (not(s.client.held.contains(it))) putIn(s, Set(it))
      else note(withChat(putIn(s, Set(it)), c => { ...c, turn: Ours }), x => { ...x, wronged: x.wronged or x.quiet })
  }
  pure def save(t: State): State =
    note(withChat(t, c => { ...c, fresh: Set() }), x => { ...x, rows: x.rows.union(t.chat.fresh) })
  action saves = all { s.chat.fresh != Set(), s' = save(s) }
  // Of Pi alone: the run ends before it has begun, and the text with it.
  action runFails = all {
    s.isSure, s.chat.fresh != Set(),
    val texts = s.chat.fresh.map(it => it._1)
    val gone = withChat(withClient(s, c => { ...c, put: c.put.exclude(texts), mayStart: false }), c =>
      { ...c, fresh: Set(), turn: NoTurn })
    s' = sayNone(note(gone, x => { ...x, quiet: true }), texts)
  }
  action turnEnds = all {
    s.chat.turn != NoTurn, s.chat.fresh == Set(),
    s' = withClient(withChat(s, c => { ...c, turn: NoTurn }), c => { ...c, mayStart: true })
  }
  // From here on nothing of ours may start a turn, until the person's next prompt.
  pure def hush(t: State): State =
    note(withClient(withChat(t, c => { ...c, turn: NoTurn }), c => { ...c, mayStart: false }), x => { ...x, quiet: true })
  // Esc, an error, or a "no".
  action isStopped = all { s.chat.turn != NoTurn, s' = hush(forget(s, s.client.held.filter(it => not(it.along)))) }
  action switches = all {
    s.chat.runs, s.chat.prompt != Waits,
    s' = withChat({ ...hush(forget(save(s), s.client.held)), said: Set() }, c => { ...c, shown: 3 - c.shown })
  }
  // The old copy's texts are gone. Pi unloads none while a run is under way.
  action reloads = all {
    s.chat.runs, s.isSure implies s.chat.fresh == Set(),
    s' = withChat({ ...s, client: newCopy, connected: false, ready: false, coming: Set() }, c =>
      { ...c, prompt: if (c.prompt == Waits) Queued else c.prompt })
  }
  action compacts = all {
    not(s.isSure), s.seen.rows.exists(r => not(s.seen.hidden.contains(r._1.n))),
    s' = note(s, x => { ...x, hidden: x.rows.map(r => r._1.n) })
  }
  action killChat = all {
    s.chat.runs,
    s' = { ...s, client: newCopy, connected: false, ready: false, coming: Set(),
      chat: { ...s.chat, runs: false, turn: NoTurn, prompt: NoPrompt, queue: Set(), fresh: Set() } }
  }
  pure def opened(t: State, shown: int): State =
    note(withChat(t, c => { ...c, runs: true, proc: c.proc + 1, shown: shown }), x => { ...x, quiet: true })
  action opens(shown: int): bool = all { not(s.chat.runs), s.chat.proc < s.most.procs, s' = opened(s, shown) }

  // ---- the search ----

  pure def nothingYet(reports: Set[int], isSure: bool, without: Set[Rule], most: { texts: int, procs: int }): State = {
    val none = { debts: reports.mapBy(_ => { ...noDebt, owed: true }), made: Set() }
    { up: true, connected: false, ready: false, now: none, disk: none, isReady: Set(),
      chat: { runs: true, proc: 1, shown: 1, turn: NoTurn, prompt: NoPrompt, queue: Set(), fresh: Set() },
      client: newCopy, coming: Set(), waits: Set(), said: Set(),
      seen: { rows: Set(), hidden: Set(), back: Set(), given: Set(), quiet: true, wronged: false, hasty: false },
      isSure: isSure, without: without, most: most }
  }
  action init = { nondet isSure = Set(true, false).oneOf() s' = nothingYet(Set(1, 2), isSure, Set(), { texts: 6, procs: 4 }) }
  // For TLC, which visits every state.
  action initSmall = { nondet isSure = Set(true, false).oneOf() s' = nothingYet(Set(1), isSure, Set(), { texts: 3, procs: 2 }) }

  action goesOn = any {
    { nondet i = s.now.debts.keys().oneOf() becomesReady(i) },
    connects, saysReady, give, seesEnds, startDaemon, wait, prompts, promptBegins, saves, turnEnds,
    all { s.coming != Set(), nondet it = s.coming.oneOf() nondet isBusy = Set(true, false).oneOf() comesIn(it, isBusy) },
    all { s.chat.queue != Set(), nondet it = s.chat.queue.oneOf() lineComesUp(it) },
    all { arrivals(s) != Set(), nondet it = arrivals(s).oneOf() saysArrived(it) },
    all { asked(s) != Set(), nondet it = asked(s).oneOf() isAsked(it) },
    { nondet shown = Set(1, 2).oneOf() opens(shown) },
    { nondet isPrinted = Set(true, false).oneOf() nondet isKnown = Set(true, false).oneOf() waitEnds(isPrinted, isKnown) }
  }
  action goesWrong = any {
    killDaemon, losesConnection, waitsNoLonger, pullsBack, runFails, isStopped, switches, reloads, compacts, killChat
  }
  action step = { nondet rare = 1.to(8).oneOf() any { goesOn, all { rare == 1, goesWrong } } }
  action stepSmall = any { goesOn, goesWrong }

  // ---- what must hold ----

  val inTheConversation = s.seen.rows.union(s.chat.fresh)
  // Only proof that it is there consumes a report.
  val consumedWasSaved = s.now.debts.keys().forall(i => s.now.debts.get(i).delivery == Consumed implies
    s.seen.rows.exists(r => r._2 == 1 and r._1.reports.contains(i)))
  val onlyWhereItWasAsked = inTheConversation.forall(r => r._2 == 1)
  val repeatsAreMarked = inTheConversation.forall(a => inTheConversation.forall(b =>
    a._1.n < b._1.n implies a._1.reports.intersect(b._1.reports).subseteq(b._1.marked)))
  val nothingStartsUnwanted = not(s.seen.wronged)
  val nothingGoesAgainTooSoon = not(s.seen.hasty)
  // A wait still takes one that isn't sent any more.
  val offeredTwiceAtMost = s.now.debts.keys().forall(i => s.seen.given.filter(it =>
    it.proc != 0 and it.reports.contains(i) and not(s.seen.back.contains(it.n))).size() <= 2)
  // From every state: once all of them run, and the person has the conversation shown and sends something, no report is
  // left reserved. So each has arrived, can be given, or is listed as one that may not have arrived.
  val nothingStaysReserved = {
    val up = if (s.up) s else { ...s, up: true, now: s.disk }
    val noWait = up.now.made.filter(m => m.text.proc == 0 and m.isOpen).fold(up, (u, m) => settled(u, m.text.n, Lost))
    val there = if (s.chat.runs) noWait else opened(noWait, 1)
    val at = { ...seeEnds(save({ ...there, waits: Set() })), connected: true }
    val shown = withChat(at, c => { ...c, shown: 1, prompt: NoPrompt })
    val met = shown.coming.fold(shown, (u, it) => comes(u, it, true))
    val arrived = arrivals(met).fold(met, (u, it) => say(u, it.n, Arrived))
    val said = forget(withClient(arrived, c => { ...c, put: Set() }), arrived.client.held)
    asked(said).fold(said, (u, it) => look(u, it)).now.debts.those(open) == Set()
  }

  val safety = and {
    consumedWasSaved, onlyWhereItWasAsked, repeatsAreMarked, nothingStartsUnwanted, nothingGoesAgainTooSoon, offeredTwiceAtMost,
    nothingStaysReserved
  }
}
