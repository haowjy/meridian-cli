module worker_delivery {
  // The child's prompt ID is fixed for this debt. The parent's journal holds
  // intent (which reserves the handoff) and consumption; active waits are volatile.
  type Delivery = NoneDue | Reserved | UnknownOnce | Uncertain | Consumed
  type Wait = NoWait | OwedWait | ReadOnly
  type Reply = Pending | Read | OnItsWay | WaitTook | WaitTimedOut | KeyConflict | NeedsUpgrade | MayHaveArrived
  type Debt = {
    owed: bool, upgradeNotified: bool, delivery: Delivery, generation: int, submissions: int,
    wait: Wait, resolved: int, receipt: Reply, reply: Reply, replies: int
  }
  pure val emptyDebt: Debt = {
    owed: false, upgradeNotified: false, delivery: NoneDue, generation: 0, submissions: 0,
    wait: NoWait, resolved: 0, receipt: Pending, reply: Pending, replies: 0
  }
  pure def outstanding(d: Debt): bool = d.owed and d.delivery != Consumed
  pure def held(d: Debt): bool = outstanding(d) and not(d.upgradeNotified)
  pure def mayPlan(d: Debt): bool =
    outstanding(d) and d.wait != OwedWait and Set(NoneDue, UnknownOnce).contains(d.delivery)
  pure def succeeded(d: Debt): Debt = { ...d, delivery: Consumed }
  pure def notSent(d: Debt): Debt =
    { ...d, delivery: if (d.generation == 0) NoneDue else UnknownOnce }
  pure def uncertain(d: Debt): Debt =
    { ...d, delivery: if (d.generation == 0) UnknownOnce else Uncertain, generation: 1 }
}
