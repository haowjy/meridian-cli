module worker_delivery {
  // The child's assignment ID is fixed for this debt. The parent's journal holds
  // intent (which reserves the handoff) and consumption; active waits are volatile.
  type Delivery = NoneDue | Reserved | UnknownOnce | Uncertain | Consumed
  type Wait = NoWait | OwedWait | ReadOnly
  type Reply = Pending | Read | OnItsWay | WaitTook | WaitTimedOut | KeyConflict | MayHaveArrived
  type Debt = {
    owed: bool, delivery: Delivery, generation: int, submissions: int,
    seen: bool, wait: Wait, resolved: int, receipt: Reply, reply: Reply, replies: int
  }
  pure val emptyDebt: Debt = {
    owed: false, delivery: NoneDue, generation: 0, submissions: 0,
    seen: false, wait: NoWait, resolved: 0, receipt: Pending, reply: Pending, replies: 0
  }
  pure def outstanding(d: Debt): bool = d.owed and d.delivery != Consumed
  // A second unknown fate itself releases the parent's assignment, whether or not anyone
  // reads the report. Until someone does, it shows as one that may not have arrived.
  pure def held(d: Debt): bool = outstanding(d) and d.delivery != Uncertain
  pure def marked(d: Debt): bool = d.delivery == Uncertain and not(d.seen)
  pure def mayPlan(d: Debt): bool =
    outstanding(d) and d.wait != OwedWait and Set(NoneDue, UnknownOnce).contains(d.delivery)
  pure def succeeded(d: Debt): Debt = { ...d, delivery: Consumed }
  pure def notSent(d: Debt): Debt =
    { ...d, delivery: if (d.generation == 0) NoneDue else UnknownOnce }
  pure def uncertain(d: Debt): Debt =
    { ...d, delivery: if (d.generation == 0) UnknownOnce else Uncertain, generation: 1 }
}
