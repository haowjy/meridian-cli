module worker_delivery {
  // The child's prompt ID is fixed for this debt. The parent's journal holds
  // intent, ownership of the handoff, and consumption; active waits are volatile.
  type Delivery = NoneDue | Intended | Handed | UnknownOnce | Uncertain | Consumed
  type Wait = NoWait | OwedWait | ReadOnly
  type Reply = Pending | Read | OnItsWay | WaitTook | WaitTimedOut | KeyConflict
  type Debt = {
    owed: bool, delivery: Delivery, generation: int, submissions: int,
    wait: Wait, resolved: int, receipt: Reply, reply: Reply, replies: int
  }
  pure val emptyDebt: Debt = {
    owed: false, delivery: NoneDue, generation: 0, submissions: 0,
    wait: NoWait, resolved: 0, receipt: Pending, reply: Pending, replies: 0
  }
  pure def held(d: Debt): bool = d.owed and d.delivery != Consumed
  pure def mayPlan(d: Debt): bool =
    held(d) and d.wait != OwedWait and Set(NoneDue, UnknownOnce).contains(d.delivery)
  pure def mayHand(d: Debt): bool = d.delivery == Intended and d.wait != OwedWait
  pure def succeeded(d: Debt): Debt = { ...d, delivery: Consumed }
  pure def notSent(d: Debt): Debt =
    { ...d, delivery: if (d.generation == 0) NoneDue else UnknownOnce }
  pure def uncertain(d: Debt): Debt =
    { ...d, delivery: if (d.generation == 0) UnknownOnce else Uncertain, generation: 1 }
}
