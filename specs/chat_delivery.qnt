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
    // Of Codex alone: of its server, of its client, and of the daemon towards that.
    | StartsOnlyAlone | EndIsInTheFile | NoReplyIsNoProof | TakenInOpens | AsksAboutAllOfItsOwn
    | OldPromptOpensNothing | AbsentOnlyForSure | UnclearIsUnknown
    // Of OpenCode alone, whose server takes a turn in beside another.
    | GateKeepsApart | LaterEndsTheHold
    // Of agy alone, whose client reads later that a turn has ended.
    | EveryEndCounts
  // Claude: a row that isn't found may have been hidden by a compaction. Pi: it was never there. Codex: Meridian's client
  // isn't in the CLI but in a program of its own, and the CLI's server answers, shows and saves in steps of their own.
  // OpenCode: such a client too. The server saves, begins the turn and only then answers, and an undo may delete a row.
  // agy: such a client too. A message without a text begins the turn, and a hook of agy's gets the text from the client before
  // the model is asked. It saves that, unless it no longer waited for the hook.
  type Cli = Claude | Pi | Codex | OpenCode | Agy

  // Of one offer, or of the answer to a `spawn wait`. `marked`: those that it says may have arrived before.
  // `along`: it goes with a prompt of the person's. The one that a chat is started with is such a prompt too: it comes as an
  // offer, and what else there is for the chat goes along with it.
  type Text = { n: int, reports: Set[int], marked: Set[int], along: bool, proc: int }
  type Made = { text: Text, isOpen: bool } // no longer open: nobody could tell, and the next client is asked once more
  type Journal = { debts: Debts, made: Set[Made] }
  type Turn = NoTurn | Theirs | Ours | ByItself // the last of those whose client is outside
  // `Waits`: held up until the daemon has answered, for a moment at most.
  type Prompt = NoPrompt | Waits | Queued
  type Chat = { runs: bool, proc: int, shown: int, turn: Turn, prompt: Prompt,
    isOld: bool, // of those with a server: the queued prompt was sent before the last stop or switch
    queue: Set[Text], // submitted lines, which carry no text
    fresh: Set[(Text, int)], // put into a conversation and not saved yet
    // Of those with a server. `sent`: it has the request and hasn't acted on it.
    // Of Codex and agy. `dropped`: with the prompt that it went along with, by an Esc or a hook, or what agy didn't take from
    // its own. `ended`: the end of that turn is in the file.
    sent: Set[Text], dropped: Set[Text], ended: Set[Text],
    inbox: Set[Text] } // of OpenCode alone: saved, and in no turn yet
  // The memory of one copy of the client. `held`: the texts that no conversation has yet.
  // Of Codex alone: `isThere` though the CLI runs, the items that it `saw`, and the requests whose reply it `missed`,
  // or got as an `unclear` error.
  // Of OpenCode, too: `isThere`, what it `missed`, and as `unclear` what it couldn't find then. Of OpenCode alone: it is `asking`
  // whether something is in the way of one, and that one `mayGo`.
  type Client = { mayStart: bool, held: Set[Text], put: Set[Text], isThere: bool, saw: Set[Text], missed: Set[Text],
    unclear: Set[Text], asking: Set[Text], mayGo: Set[Text],
    unheard: Set[Turn] } // of agy alone: the one that failed, until the client reads so
  // What nobody in here knows. `back`: said not to have arrived. `quiet`: nothing of ours may start a turn.
  type Seen = { rows: Set[(Text, int)], hidden: Set[int], back: Set[int], given: Set[Text], quiet: bool, wronged: bool,
    hasty: bool, // given again while the client could still say that it had arrived
    shown: Set[Text], mixed: bool } // items that Codex showed; one of ours began in somebody else's turn (OpenCode: the person's)
  type State = {
    up: bool, connected: bool, ready: bool, now: Journal, disk: Journal, isReady: Set[int],
    chat: Chat, client: Client, coming: Set[Text], waits: Set[Text], seen: Seen,
    said: Set[int], // the offers that this client was asked about, since it is connected and shows this conversation
    cli: Cli, other: bool, // whether another chat shows conversation 1, while this one shows the second
    without: Set[Rule], most: { texts: int, procs: int } // of the search, not of the design
  }
  var s: State

  pure def keeps(t: State, rule: Rule): bool = not(t.without.contains(rule))
  pure def record(t: State, j: Journal): State = { ...t, now: j, disk: j }
  pure def withClient(t: State, f: Client => Client): State = { ...t, client: f(t.client) }
  pure def withChat(t: State, f: Chat => Chat): State = { ...t, chat: f(t.chat) }
  pure def note(t: State, f: Seen => Seen): State = { ...t, seen: f(t.seen) }
  pure val newCopy: Client = { mayStart: false, held: Set(), put: Set(), isThere: true, saw: Set(), missed: Set(), unclear: Set(),
    asking: Set(), mayGo: Set(), unheard: Set() }
  pure def hasServer(t: State): bool = Set(Codex, OpenCode).contains(t.cli)
  // Its client is a program of its own, and knows what it was given for as long as it runs.
  pure def isOutside(t: State): bool = hasServer(t) or t.cli == Agy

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
    t.client.held == Set(), t.client.isThere, t.chat.sent == Set(), t.client.unheard == Set(),
    t.cli == OpenCode implies t.client.asking.union(t.client.put) == Set()
  }
  action saysReady = all { s.up, s.connected, not(s.ready), isReadyNow(s), s' = { ...s, ready: true } }
  // By its own look, or because the next turn's hook asks: whoever comes first reads all turns since the last that it knew of.
  pure def hears(t: State): State =
    if (t.client.unheard == Set() or not(keeps(t, EveryEndCounts))) t
    else withClient(forget(t, t.client.held), c => { ...c, mayStart: false, unheard: Set() })
  action looksAtTurns = all { s.cli == Agy, s.client.unheard != Set(), s.client.isThere, s' = hears(s) }
  // agy's hook has it, for the conversation on the screen. Whether agy takes it nobody knows yet.
  pure def hooked(t: State, texts: Set[Text]): State =
    withChat(withClient(t, c => { ...c, held: c.held.exclude(texts), put: c.put.union(texts) }), c =>
      { ...c, fresh: c.fresh.union(texts.map(it => (it, c.shown))) })
  // Whoever has the box in use answers the same as one that isn't ready any more.
  pure def comes(t: State, it: Text, isBusy: bool): State = {
    val isWanted = if (it.along) t.chat.prompt == Waits else isReadyNow(t) and not(isBusy)
    val here = { ...t, coming: t.coming.exclude(Set(it)) }
    if (t.cli == Codex)
      if (isWanted and t.chat.shown == 1)
        note(withChat(withClient(here, c => { ...c, put: c.put.union(Set(it)) }), c => { ...c, sent: c.sent.union(Set(it)),
          prompt: if (it.along) Queued else c.prompt }), x => { ...x, wronged: x.wronged or (not(it.along) and x.quiet) })
      else say(here, it.n, NotArrived)
    else if (t.cli == OpenCode)
      if (isWanted and t.chat.shown == 1) withClient(here, c => { ...c, asking: Set(it) }) else say(here, it.n, NotArrived)
    // The hook waits for it, and has it now.
    else if (t.cli == Agy and it.along)
      if (isWanted and t.chat.shown == 1) hooked(withChat(here, c => { ...c, prompt: Queued }), Set(it)) else say(here, it.n, NotArrived)
    else if ((isWanted and t.chat.shown == 1) or not(keeps(t, CheckWhenItComes)))
      withChat(withClient(here, c => { ...c, held: c.held.union(Set(it)) }), c =>
        { ...c, queue: c.queue.union(Set(it)), prompt: if (it.along and isWanted) Queued else c.prompt })
    else say(here, it.n, NotArrived)
  }
  action comesIn(it: Text, isBusy: bool): bool = all { s.coming.contains(it), s' = comes(s, it, isBusy) }

  pure def isSaved(t: State, it: Text): bool = t.seen.rows.exists(r => r._1 == it)
  // OpenCode's word for it is its answer, which comes once the turn has begun.
  pure def isAnswered(t: State, it: Text): bool =
    t.cli == OpenCode implies not(t.client.missed.contains(it)) and (it.along or not(t.chat.inbox.contains(it)))
  // The model may have only a summary in its place.
  pure def isSummedUp(t: State, it: Text): bool = t.cli == Agy and t.seen.hidden.contains(it.n)
  pure def arrivals(t: State): Set[Text] =
    t.client.put.filter(it => (isSaved(t, it) and isAnswered(t, it) and not(isSummedUp(t, it))) or not(keeps(t, SavedIsArrived)))
  action saysArrived(it: Text): bool = all {
    s.up, s.connected, arrivals(s).contains(it),
    s' = say(withClient(s, c => { ...c, put: c.put.exclude(Set(it)) }), it.n, Arrived)
  }
  // Those that this copy knows nothing of. It looks for them in the conversation that is shown.
  pure def asked(t: State): Set[Text] = {
    val known = t.client.held.union(t.client.put).union(t.client.asking).union(t.coming).union(t.waits)
    val made = t.now.made.filter(m => (not(m.isOpen) or m.text.proc == t.chat.proc) and m.text.proc != 0)
    // Whoever has to look into the conversation can't while another one is shown. A server's client knows what it was given.
    val isItsOwn = isOutside(t) and keeps(t, AsksAboutAllOfItsOwn)
    val askable = if (t.chat.shown == 1 or not(keeps(t, AskOnlyOfShown))) made
      else made.filter(m => isItsOwn and m.isOpen and m.text.proc == t.chat.proc)
    if (keeps(t, AskWhenConnected)) askable.map(m => m.text).exclude(known).filter(it => not(t.said.contains(it.n)))
    else Set()
  }
  // What another process saved may have come after this one had loaded the conversation.
  pure def look(t: State, it: Text): State = {
    val isInView = keeps(t, LooksAfresh) or it.proc == t.chat.proc
    val isFound = isInView and t.seen.rows.contains((it, t.chat.shown)) and not(t.seen.hidden.contains(it.n))
    // Of what a server's own client was never given it knows that. Another one's may have been shown, and not saved.
    val isSure = t.cli == Pi or (isOutside(t) and it.proc == t.chat.proc)
    // What it has said once it says again.
    if (t.client.unclear.contains(it)) say(t, it.n, Lost)
    else say(t, it.n, if (isFound) Arrived else if (isSure or not(keeps(t, NotFoundIsUnknown))) NotArrived else Lost)
  }
  action isAsked(it: Text): bool = all {
    s.up, s.connected, asked(s).contains(it), s' = look({ ...s, said: s.said.union(Set(it.n)) }, it)
  }
  action connects = all { s.up, s.chat.runs, s.client.isThere, not(s.connected), s' = { ...s, connected: true, said: Set() } }
  action losesConnection = all { s.connected, s' = { ...s, connected: false, ready: false, coming: Set() } }

  // ---- the person and the CLI ----

  // OpenCode's gate. What is only being asked for isn't sent any more, once a request of the person's comes.
  pure def withdraw(t: State): State =
    if (not(keeps(t, GateKeepsApart))) t
    else sayNone(withClient(t, c => { ...c, asking: Set(), mayGo: Set() }), t.client.asking)
  // And theirs wait while one of ours is on its way.
  pure def isShut(t: State): bool =
    t.cli == OpenCode and t.client.put.exclude(t.client.missed).intersect(t.chat.sent.union(t.chat.inbox)).exists(it => not(it.along))

  // It takes along what is there. Ours that hasn't begun is taken back first.
  pure def pressed(before: State): State = {
    val isInTurn = before.chat.turn != NoTurn
    val t = if (isInTurn) before else hears(before)
    // The hook of agy asks once the prompt has begun the turn, and is given what was held for a turn of ours.
    val back = if (t.cli != Agy) withdraw(forget(t, t.client.held)) else if (isInTurn) t else hooked(t, t.client.held)
    val alone = note(withClient(back, c => { ...c, mayStart: false }), x => { ...x, quiet: false })
    val quiet = withChat({ ...alone, ready: false }, c => { ...c, isOld: false })
    val which = if (t.up and t.connected and t.chat.shown == 1 and t.seen.given.size() < t.most.texts and
      (t.cli == Agy implies not(isInTurn) and t.client.held == Set())) forPrompt(quiet) else Set()
    if (which == Set()) withChat(quiet, c => { ...c, prompt: Queued })
    else {
      val made = offer(quiet, which, true)
      withChat({ ...made._1, coming: t.coming.union(Set(made._2)) }, c => { ...c, prompt: Waits })
    }
  }
  // OpenCode's TUI reaches its server through the shim alone.
  action prompts = all {
    s.chat.runs, s.chat.prompt == NoPrompt, s.cli == OpenCode implies s.client.isThere, s' = pressed(s)
  }
  action waitsNoLonger = all { s.chat.prompt == Waits, s' = withChat(withdraw(s), c => { ...c, prompt: Queued }) }
  action pullsBack = all {
    not(isOutside(s)), s.chat.prompt == Queued,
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
    s.chat.prompt == Queued, s.cli == Codex implies s.chat.sent.filter(it => not(it.along)) == Set(),
    keeps(s, GateKeepsApart) implies not(isShut(s)),
    val begun = note(putIn(hears(s), s.chat.queue.filter(it => it.along)), x => { ...x, quiet: x.quiet and s.chat.isOld })
    val turn = if (s.chat.isOld and keeps(s, OldPromptOpensNothing)) ByItself else Theirs
    val taken = if (s.cli == Codex) takeIn(begun, begun.chat.sent) else begun
    s' = withChat(taken, c => { ...c, prompt: NoPrompt, isOld: false, turn: turn, inbox: if (c.shown == 1) Set() else c.inbox })
  }

  // ---- what Codex's server does with a request ----

  pure def takeIn(t: State, texts: Set[Text]): State = withChat(t, c =>
    { ...c, sent: c.sent.exclude(texts), fresh: c.fresh.union(texts.map(it => (it, 1))) })
  // One of ours. It compares and starts in one step.
  action takesIn(it: Text): bool = all {
    s.cli == Codex, s.chat.sent.contains(it), not(it.along),
    val isAlone = s.chat.turn == NoTurn or s.chat.shown != 1
    s' = if (isAlone or not(keeps(s, StartsOnlyAlone)))
        note(withChat(takeIn(s, Set(it)), c => { ...c, turn: if (c.shown == 1) Ours else c.turn }), x =>
          { ...x, mixed: x.mixed or not(isAlone) })
      else {
        val refused = withChat(s, c => { ...c, sent: c.sent.exclude(Set(it)), dropped: c.dropped.union(Set(it)) })
        if (s.client.missed.contains(it) or not(s.client.put.contains(it))) refused
        else say(withClient(refused, c => { ...c, put: c.put.exclude(Set(it)) }), it.n, NotArrived)
      }
  }
  // An Esc right behind it, or the person's own hook. The answer was that it was taken all the same.
  action isDropped = all {
    s.cli == Codex, s.chat.prompt == Queued, s.chat.sent.filter(it => not(it.along)) == Set(),
    val gone = withChat(s, c => { ...c, prompt: NoPrompt, turn: NoTurn, sent: Set(), dropped: c.dropped.union(c.sent) })
    s' = note(withClient(gone, c => { ...c, mayStart: not(keeps(s, TakenInOpens)) }), x => { ...x, quiet: true })
  }
  action missesReply(it: Text): bool = all {
    hasServer(s), s.client.put.contains(it), s.chat.sent.union(s.chat.inbox).contains(it), not(s.client.missed.contains(it)),
    val isHarmless = s.cli == OpenCode and it.along
    s' = withClient(s, c => { ...c, missed: c.missed.union(Set(it)), mayStart: isHarmless and c.mayStart })
  }
  // An error that doesn't say whether it was taken in, and it still may be. The client looks once and leaves it at that.
  action errsUnclearly(it: Text): bool = all {
    s.cli == Codex, s.up, s.connected, s.client.put.contains(it), not(s.client.missed.contains(it)),
    val fate = if (isSaved(s, it)) Arrived else if (keeps(s, UnclearIsUnknown)) Lost else NotArrived
    val unclear = if (fate == Lost) Set(it) else Set()
    s' = say(withClient(s, c => { ...c, put: c.put.exclude(Set(it)), mayStart: false, unclear: c.unclear.union(unclear) }), it.n, fate)
  }
  action showsItem(it: Text): bool = all {
    s.cli == Codex, s.chat.fresh.exists(r => r._1 == it), not(s.seen.shown.contains(it)),
    s' = note(withClient(s, c => { ...c, saw: if (c.isThere) c.saw.union(Set(it)) else c.saw }), x =>
      { ...x, shown: x.shown.union(Set(it)) })
  }
  // A turn that the server begins, such as a goal's.
  action beginsByItself = all {
    isOutside(s), s.chat.runs, s.chat.turn == NoTurn, s.cli == Agy implies s.chat.prompt == NoPrompt,
    val at = hears(s)
    s' = withChat(hooked(at, at.client.held), c => { ...c, turn: ByItself })
  }

  // ---- what agy does ----

  // The message begins a turn, whether anything is still held for it or not. In a conversation that isn't shown nobody sees that.
  action messageComesUp(it: Text): bool = all {
    s.cli == Agy, s.chat.queue.contains(it), s.chat.turn == NoTurn, s.chat.prompt == NoPrompt,
    val read = withChat(s, c => { ...c, queue: c.queue.exclude(Set(it)) })
    s' = if (s.chat.shown != 1) read
      else {
        val at = hears(read)
        note(withChat(hooked(at, at.client.held), c => { ...c, turn: Ours }), x =>
          { ...x, wronged: x.wronged or (x.quiet and at.client.held != Set()) })
      }
  }
  // It doesn't wait for its hook any more, or somebody else has asked in its place.
  action isIgnored(it: Text): bool = all {
    s.cli == Agy, s.chat.fresh.exists(r => r._1 == it),
    s' = withChat(s, c => { ...c, fresh: c.fresh.filter(r => r._1 != it), dropped: c.dropped.union(Set(it)) })
  }
  // No turn has come for it in time.
  action givesUp = all {
    s.cli == Agy, s.client.held != Set(), s' = withClient(forget(s, s.client.held), c => { ...c, mayStart: false })
  }

  // ---- what OpenCode's client and server do ----

  // Along with a prompt goes nothing while a turn runs, and the prompt goes at once.
  action asksForRoom(it: Text): bool = all {
    s.client.asking.contains(it), not(s.client.mayGo.contains(it)),
    s' = if (s.chat.turn == NoTurn) withClient(s, c => { ...c, mayGo: Set(it) })
      else {
        val alone = withClient(s, c => { ...c, asking: Set() })
        say(withChat(alone, c => { ...c, prompt: if (it.along and c.prompt == Waits) Queued else c.prompt }), it.n, NotArrived)
      }
  }
  // A turn that the server began meanwhile is seen by nobody.
  action posts(it: Text): bool = all {
    s.client.mayGo.contains(it),
    val out = withClient(s, c => { ...c, asking: Set(), mayGo: Set(), put: c.put.union(Set(it)) })
    s' = note(withChat(out, c => { ...c, sent: c.sent.union(Set(it)) }), x => { ...x, wronged: x.wronged or x.quiet })
  }
  pure def savePost(t: State, which: Set[Text]): State =
    note(withChat(t, c => { ...c, sent: c.sent.exclude(which), inbox: c.inbox.union(which) }), x =>
      { ...x, rows: x.rows.union(which.map(it => (it, 1))) })
  action savesPost(it: Text): bool = all { s.cli == OpenCode, s.chat.sent.contains(it), s' = savePost(s, Set(it)) }
  // Into whatever turn runs. With one that nobody waits for any more, that may be the person's.
  action beginsPost(it: Text): bool = all {
    s.chat.inbox.contains(it), not(it.along),
    val isHere = s.chat.shown == 1
    s' = note(withChat(s, c => { ...c, inbox: c.inbox.exclude(Set(it)), turn: if (isHere and c.turn == NoTurn) Ours else c.turn }), x =>
      { ...x, mixed: x.mixed or (isHere and s.chat.turn == Theirs and s.client.put.exclude(s.client.missed).contains(it)) })
  }
  // The prompt that it went along with goes on with the answer.
  action goesOnWithIt(it: Text): bool = all {
    s.cli == OpenCode, s.chat.prompt == Waits, it.along, s.client.asking == Set(), s.coming == Set(), isSaved(s, it),
    s' = withChat(s, c => { ...c, prompt: Queued })
  }
  // Once, and leaves it at that. What isn't there an undo may have deleted, or it is saved after that.
  pure def lookFor(t: State, it: Text): State = {
    val fate = if (isSaved(t, it) and not(t.seen.hidden.contains(it.n))) Arrived
      else if (keeps(t, NoReplyIsNoProof)) Lost else NotArrived
    val unclear = if (fate == Lost) Set(it) else Set()
    say(withClient(t, c => { ...c, put: c.put.exclude(Set(it)), unclear: c.unclear.union(unclear) }), it.n, fate)
  }
  pure def toLookFor(t: State): Set[Text] =
    if (t.cli == OpenCode) t.client.put.intersect(t.client.missed) else t.client.put.filter(it => isSummedUp(t, it))
  action looksFor(it: Text): bool = all { s.up, s.connected, toLookFor(s).contains(it), s' = lookFor(s, it) }

  // ---- how Codex and agy tell that one isn't there, and what ends ----

  // By the end of its turn. The file has everything in the order in which it happened.
  pure def notThere(t: State): Set[Text] = if (not(Set(Codex, Agy).contains(t.cli))) Set() else t.client.put.filter(it => or {
    t.chat.ended.contains(it) and not(t.client.missed.contains(it)) and not(isSaved(t, it)),
    not(keeps(t, EndIsInTheFile)) and (t.chat.turn == NoTurn or t.cli == Agy) and not(t.chat.sent.contains(it)) and not(isSaved(t, it)),
    not(keeps(t, NoReplyIsNoProof)) and t.client.missed.contains(it) and t.chat.turn == NoTurn and not(isSaved(t, it))
  })
  // What agy didn't take it wouldn't take the next time either.
  action saysNotThere(it: Text): bool = all {
    s.up, s.connected, notThere(s).contains(it),
    s' = say(withClient(s, c => { ...c, put: c.put.exclude(Set(it)), mayStart: c.mayStart and s.cli != Agy }), it.n, NotArrived)
  }
  // The server is gone, and what it hadn't saved. Its shim, if there is one, looks into the file a last time, and may not be
  // able to read or to find it.
  pure def lastLook(t: State, isRead: bool): State = {
    val isSure = isRead or not(keeps(t, AbsentOnlyForSure))
    if (not(t.client.isThere)) t
    else t.client.put.fold(t, (u, it) => say(u, it.n,
      if (isRead and isSaved(t, it)) Arrived else if (t.client.saw.contains(it) or not(isSure)) Lost else NotArrived))
  }
  // Its server goes on until the daemon has ended it, and may save meanwhile. The same when the shim couldn't end it. agy goes on
  // until the person ends it.
  action shimDies = all {
    isOutside(s), s.chat.runs, s.client.isThere,
    val told = if (keeps(s, AbsentOnlyForSure) or s.cli != Codex) s else lastLook(s, true)
    val chat = if (s.cli != Codex) s.chat else { ...s.chat, sent: Set(), dropped: s.chat.dropped.union(s.chat.sent) }
    s' = { ...told, client: { ...newCopy, isThere: false }, connected: false, ready: false, coming: Set(),
      chat: { ...chat, prompt: NoPrompt } }
  }

  // Another chat opens the conversation that this one has left. What it is given arrives.
  action otherOpens = all { s.chat.runs, s.chat.shown == 2, not(s.other), s' = { ...s, other: true } }
  action otherCloses = all { s.other, s' = { ...s, other: false } }
  action otherPrompts = all {
    s.up, s.other, s.seen.given.size() < s.most.texts, forPrompt(s) != Set(),
    val made = offer({ ...s, chat: { ...s.chat, proc: 0 } }, forPrompt(s), true)
    s' = settled(note({ ...made._1, chat: s.chat }, x => { ...x, rows: x.rows.union(Set((made._2, 1))) }), made._2.n, Arrived)
  }
  action lineComesUp(it: Text): bool = all {
    s.cli != Agy, s.chat.queue.contains(it), not(it.along), s.chat.turn == NoTurn,
    s' = if (not(s.client.held.contains(it))) putIn(s, Set(it))
      else note(withChat(putIn(s, Set(it)), c => { ...c, turn: Ours }), x => { ...x, wronged: x.wronged or x.quiet })
  }
  pure def save(t: State): State =
    note(withChat(t, c => { ...c, fresh: Set(), dropped: Set(), ended: c.ended.union(c.dropped) }), x => { ...x, rows: x.rows.union(t.chat.fresh) })
  action saves = all { s.chat.fresh != Set() or s.chat.dropped != Set(), s' = save(s) }
  // Of Pi alone: the run ends before it has begun, and the text with it.
  action runFails = all {
    s.cli == Pi, s.chat.fresh != Set(),
    val texts = s.chat.fresh.map(it => it._1)
    val gone = withChat(withClient(s, c => { ...c, put: c.put.exclude(texts), mayStart: false }), c =>
      { ...c, fresh: Set(), turn: NoTurn })
    s' = sayNone(note(gone, x => { ...x, quiet: true }), texts)
  }
  action turnEnds = all {
    // Codex ends a turn also when its file couldn't be written.
    s.chat.turn != NoTurn, s.cli == Codex or s.chat.fresh == Set(),
    // One that began by itself opens nothing that waits for the person, and neither does one of ours of those whose client is outside.
    // After a post without an answer OpenCode's chat starts nothing any more, if that one may have begun a turn.
    val opens = (s.chat.turn == Theirs or (s.chat.turn == Ours and not(isOutside(s)))) and
      (s.cli == OpenCode implies s.client.missed.filter(it => not(it.along)) == Set())
    // Two of agy's turns look like one to whoever has missed how the first ended.
    val looksLikeTheirs = s.client.unheard.contains(Theirs)
    s' = withClient(withChat(s, c => { ...c, turn: NoTurn }), c =>
      { ...c, mayStart: opens or looksLikeTheirs or c.mayStart, unheard: Set() })
  }
  // From here on nothing of ours may start a turn, until the person's next prompt. OpenCode gets the person's requests in the
  // order in which they came, so a prompt that is held up goes on before this, with nothing.
  pure def hush(t: State): State = {
    val isLetGo = t.cli == OpenCode and t.chat.prompt == Waits and keeps(t, LaterEndsTheHold)
    val prompt = if (isLetGo) Queued else t.chat.prompt
    val chat = withChat(t, c => { ...c, turn: NoTurn, prompt: prompt, isOld: hasServer(t) and prompt == Queued })
    note(withClient(chat, c => { ...c, mayStart: false, unheard: Set() }), x => { ...x, quiet: true })
  }
  // Esc, an error, or a "no". In agy only an error: after the others the report says that the work stays stopped, so there they
  // end a turn as any other. A prompt that was queued agy sends after an error too, and that one brings the person back. Its client
  // reads of the error later, when the next turn may run already.
  action isStopped = all {
    s.chat.turn != NoTurn,
    s' = if (s.cli != Agy) hush(withdraw(forget(s, s.client.held.filter(it => not(it.along)))))
      else note(withClient(withChat(s, c => { ...c, turn: NoTurn }), c =>
        { ...c, unheard: if (c.isThere) Set(s.chat.turn) else Set() }), x => { ...x, quiet: true })
  }
  action switches = all {
    s.chat.runs, s.chat.prompt != Waits, not(s.other),
    val left = if (isOutside(s)) withdraw(s) else save(s)
    s' = withChat({ ...hush(forget(left, s.client.held)), said: Set() }, c =>
      { ...c, shown: 3 - c.shown, prompt: if (s.cli == Agy) NoPrompt else c.prompt })
  }
  // The old copy's texts are gone. Pi unloads none while a run is under way.
  action reloads = all {
    not(isOutside(s)), s.chat.runs, s.cli == Pi implies s.chat.fresh == Set(),
    s' = withChat({ ...s, client: newCopy, connected: false, ready: false, coming: Set() }, c =>
      { ...c, prompt: if (c.prompt == Waits) Queued else c.prompt })
  }
  // In OpenCode it is an undo that takes them away. agy keeps them, and the model may get a summary in their place.
  action compacts = all {
    Set(Claude, OpenCode, Agy).contains(s.cli), s.seen.rows.exists(r => not(s.seen.hidden.contains(r._1.n))),
    s' = note(s, x => { ...x, hidden: x.rows.map(r => r._1.n) })
  }
  action killChat = dies(true)
  action dies(isRead: bool): bool = all {
    s.chat.runs, Set(Codex, Agy).contains(s.cli) or isRead,
    val told = if (s.cli == Codex) lastLook(s, isRead) else if (s.cli == Agy) lastLook(forget(s, s.client.held), isRead) else s
    s' = { ...told, client: newCopy, connected: false, ready: false, coming: Set(), other: false,
      chat: { ...s.chat, runs: false, turn: NoTurn, prompt: NoPrompt, isOld: false, queue: Set(), fresh: Set(),
        sent: Set(), dropped: Set(), ended: Set(), inbox: Set() } }
  }
  pure def opened(t: State, shown: int): State =
    note(withChat(t, c => { ...c, runs: true, proc: c.proc + 1, shown: shown }), x => { ...x, quiet: true })
  action opens(shown: int): bool = all { not(s.chat.runs), s.chat.proc < s.most.procs, s' = opened(s, shown) }

  // ---- the search ----

  pure def nothingYet(reports: Set[int], cli: Cli, without: Set[Rule], most: { texts: int, procs: int }): State = {
    val none = { debts: reports.mapBy(_ => { ...noDebt, owed: true }), made: Set() }
    { up: true, connected: false, ready: false, now: none, disk: none, isReady: Set(),
      chat: { runs: true, proc: 1, shown: 1, turn: NoTurn, prompt: NoPrompt, isOld: false, queue: Set(), fresh: Set(),
        sent: Set(), dropped: Set(), ended: Set(), inbox: Set() },
      client: newCopy, coming: Set(), waits: Set(), said: Set(),
      seen: { rows: Set(), hidden: Set(), back: Set(), given: Set(), quiet: true, wronged: false, hasty: false,
        shown: Set(), mixed: false },
      cli: cli, other: false, without: without, most: most }
  }
  action init = { nondet cli = Set(Claude, Pi, Codex, OpenCode, Agy).oneOf() s' = nothingYet(Set(1, 2), cli, Set(), { texts: 6, procs: 4 }) }
  // For TLC, which visits every state.
  action initSmall = { nondet cli = Set(Claude, Pi, Codex, OpenCode, Agy).oneOf() s' = nothingYet(Set(1), cli, Set(), { texts: 3, procs: 2 }) }

  action goesOn = any {
    { nondet i = s.now.debts.keys().oneOf() becomesReady(i) },
    connects, saysReady, give, seesEnds, looksAtTurns, startDaemon, wait, prompts, promptBegins, saves, turnEnds,
    all { s.coming != Set(), nondet it = s.coming.oneOf() nondet isBusy = Set(true, false).oneOf() comesIn(it, isBusy) },
    all { s.chat.queue != Set(), nondet it = s.chat.queue.oneOf() any { lineComesUp(it), messageComesUp(it) } },
    all { arrivals(s) != Set(), nondet it = arrivals(s).oneOf() saysArrived(it) },
    all { asked(s) != Set(), nondet it = asked(s).oneOf() isAsked(it) },
    { nondet shown = Set(1, 2).oneOf() opens(shown) },
    all { s.chat.sent != Set(), nondet it = s.chat.sent.oneOf() takesIn(it) },
    all { s.chat.fresh != Set(), nondet it = s.chat.fresh.map(r => r._1).oneOf() showsItem(it) },
    all { notThere(s) != Set(), nondet it = notThere(s).oneOf() saysNotThere(it) },
    all { s.client.asking != Set(), nondet it = s.client.asking.oneOf() any { asksForRoom(it), posts(it) } },
    all { s.chat.sent != Set(), nondet it = s.chat.sent.oneOf() savesPost(it) },
    all { s.chat.inbox != Set(), nondet it = s.chat.inbox.oneOf() beginsPost(it) },
    all { s.client.put != Set(), nondet it = s.client.put.oneOf() goesOnWithIt(it) },
    all { toLookFor(s) != Set(), nondet it = toLookFor(s).oneOf() looksFor(it) },
    otherPrompts,
    { nondet isPrinted = Set(true, false).oneOf() nondet isKnown = Set(true, false).oneOf() waitEnds(isPrinted, isKnown) }
  }
  action goesWrong = any {
    killDaemon, losesConnection, waitsNoLonger, pullsBack, runFails, isStopped, switches, reloads, compacts, killChat, dies(false),
    givesUp, all { s.chat.fresh != Set(), nondet it = s.chat.fresh.map(r => r._1).oneOf() isIgnored(it) },
    isDropped, beginsByItself, shimDies, otherOpens, otherCloses,
    all { s.client.put != Set(), nondet it = s.client.put.oneOf() missesReply(it) },
    all { s.client.put != Set(), nondet it = s.client.put.oneOf() errsUnclearly(it) }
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
  // What Codex has shown, the model may have read, whether the file has it or not.
  val shownIsMarked = s.seen.shown.forall(a => s.seen.given.forall(b => and {
    a.n < b.n, a.reports.intersect(b.reports) != Set(), inTheConversation.exists(r => r._1 == b) }
      implies a.reports.intersect(b.reports).subseteq(b.marked)))
  val nothingJoinsAnothersTurn = not(s.seen.mixed)
  // Whatever the server had begun with is done.
  pure def finished(t: State): State =
    if (t.cli == OpenCode) withdraw(withChat(savePost(t, t.chat.sent), c => { ...c, inbox: Set() })) else save(takeIn(t, t.chat.sent))
  // From every state: once all of them run, and the person has the conversation shown and sends something, no report is
  // left reserved. So each has arrived, can be given, or is listed as one that may not have arrived.
  val nothingStaysReserved = {
    val up = if (s.up) s else { ...s, up: true, now: s.disk }
    val noWait = up.now.made.filter(m => m.text.proc == 0 and m.isOpen).fold(up, (u, m) => settled(u, m.text.n, Lost))
    val there = if (s.chat.runs) noWait else opened(noWait, 1)
    val at = { ...seeEnds(finished({ ...there, waits: Set(), connected: true })), connected: true }
    val shown = withChat(at, c => { ...c, shown: 1, prompt: NoPrompt })
    val met = shown.coming.fold(shown, (u, it) => comes(u, it, true))
    val looked = toLookFor(met).fold(met, (u, it) => lookFor(u, it))
    val arrived = arrivals(looked).fold(looked, (u, it) => say(u, it.n, Arrived))
    val without = notThere(arrived).fold(arrived, (u, it) => say(u, it.n, NotArrived))
    // Codex may still act on a request whose reply was lost. Only the end of its server settles that.
    val unanswered = without.client.put.filter(it => without.client.missed.contains(it) and not(isSaved(without, it)))
    val said = forget(withClient(without, c => { ...c, put: unanswered }), without.client.held)
    asked(said).fold(said, (u, it) => look(u, it)).now.debts.those(open) == unanswered.map(it => it.reports).flatten()
  }

  // The same while a chat whose client is outside goes on with another conversation: whoever has opened this one can be given its
  // reports.
  val nothingStaysReservedElsewhere = (isOutside(s) and s.up and s.connected and s.chat.shown == 2 and s.waits == Set()) implies {
    val at = seeEnds(finished(s))
    val met = at.coming.fold(at, (u, it) => comes(u, it, true))
    val left = met.client.put
    asked(met).fold(met, (u, it) => look(u, it)).now.debts.those(open).subseteq(left.map(it => it.reports).flatten())
  }

  val safety = and {
    consumedWasSaved, onlyWhereItWasAsked, repeatsAreMarked, nothingStartsUnwanted, nothingGoesAgainTooSoon, offeredTwiceAtMost,
    nothingStaysReserved, shownIsMarked, nothingJoinsAnothersTurn, nothingStaysReservedElsewhere
  }
}
