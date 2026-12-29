module shim_delivery {
  // Folded from the journal of the one who is owed. An intent says which reports go together: a command that
  // carries them, or the answer to a wait.
  type Delivery =
    | NotSent
    | Reserved // by a command
    | Given // by the answer to a wait, which nobody has confirmed yet
    | UnknownOnce
    | Uncertain
    | Consumed
    | Waived
  type Debt = { owed: bool, delivery: Delivery, sent: int }
  type Fate = Arrived | NotArrived | Lost | NotKnown

  pure val noDebt: Debt = { owed: false, delivery: NotSent, sent: 0 }
  pure def isOver(d: Debt): bool = Set(Consumed, Waived).contains(d.delivery)
  // A second unknown fate itself releases the parent's assignment. The report shows as one that may not have
  // arrived, and only a wait still takes it.
  pure def keepsOpen(d: Debt): bool = d.owed and not(isOver(d)) and d.delivery != Uncertain
  pure def free(d: Debt): bool = d.owed and Set(NotSent, UnknownOnce, Uncertain).contains(d.delivery)
  pure def open(d: Debt): bool = Set(Reserved, Given).contains(d.delivery)
  pure def mayHaveArrived(d: Debt): bool = Set(UnknownOnce, Uncertain).contains(d.delivery)

  type Debts = int -> Debt
  pure def change(ds: Debts, which: Set[int], f: Debt => Debt): Debts =
    ds.keys().mapBy(i => if (which.contains(i)) f(ds.get(i)) else ds.get(i))
  pure def those(ds: Debts, p: Debt => bool): Set[int] = ds.keys().filter(i => p(ds.get(i)))

  // `sent` counts how often it may have reached the parent, so what is proved not to have doesn't count.
  pure def reserve(ds: Debts, which: Set[int], by: Delivery): Debts =
    ds.change(which, d => { ...d, delivery: by, sent: d.sent + 1 })
  pure def lost(d: Debt): Debt =
    if (not(open(d))) d else { ...d, delivery: if (d.sent <= 1) UnknownOnce else Uncertain }
  pure def arrived(d: Debt): Debt = if (isOver(d)) d else { ...d, delivery: Consumed }
  pure def notArrived(d: Debt): Debt =
    if (not(open(d))) d else { ...d, sent: d.sent - 1,
      delivery: if (d.sent <= 1) NotSent else UnknownOnce }
  // Nobody could tell of one that it was in, and now it is proved. It may be on its way again.
  pure def notLost(d: Debt): Debt =
    if (isOver(d)) d else { ...d, sent: d.sent - 1,
      delivery: if (open(d)) d.delivery else if (d.sent <= 1) NotSent else UnknownOnce }
  pure def settle(ds: Debts, which: Set[int], fate: Fate): Debts = ds.change(which, d => match fate {
    | Arrived => arrived(d)
    | NotArrived => notArrived(d)
    | Lost => lost(d)
    | NotKnown => d
  })

  // What an idle parent is given now. `early` are those that were ready before it became idle: with one of them, all
  // that are ready go. Otherwise it waits for all, so that it isn't started for each.
  pure def due(ds: Debts, ready: Set[int], early: Set[int]): Set[int] = {
    val holding = ds.those(keepsOpen)
    val now = holding.intersect(ready)
    if (ds.those(open) != Set()) Set()
      else if (now.intersect(early) != Set() or now == holding) now
      else Set()
  }

  // One key, whose client waits, or prints the answer. The same key gets the same answer again.
  type Wait = { of: Set[int], takes: bool, live: bool, answered: bool, given: Set[int], confirmed: Set[int] }
  pure val noWait: Wait =
    { of: Set(), takes: false, live: false, answered: false, given: Set(), confirmed: Set() }
}
