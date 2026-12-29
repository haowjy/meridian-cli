import { existsSync, mkdirSync, watch, type FSWatcher } from "node:fs";
import { open, readFile, readdir } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import path from "node:path";

import type { ExtensionAPI, ExtensionContext, InputEvent, Theme } from "@earendil-works/pi-coding-agent";

import { readBashRecords } from "../../shared/bash_records";
import { readPrivateJson, writeJsonAtomic } from "../../shared/json_file";
import { runMeridianCommand } from "../../shared/meridian_cli";
import { PromptInFlight } from "../../shared/prompt_in_flight";
import { admitDelivery, admittedWorkIds, readCurrentObservations, readDeliveryReceipts, readLegacyDeliveryReceipts, readLegacyObservations, reservedLaunchKeys, type WaitReservation } from "../../shared/delivery_receipts";
import {
  currentSpawnIdFromEnv,
  owedParentIdsFromEnv,
  resolveBashRecordsPath,
  resolveClearedLaunchesPath,
  resolveDeliveryReceiptsPath,
  resolveLaunchArchivePath,
  resolveLegacyClearedSpawnsPath,
  resolvePiBashDir,
  resolveReportPath,
  resolveUsageLimitPath,
  resolveSpawnsDir,
} from "../../shared/pi_state_paths";
import type { BashRecordsFile, SpawnStateFile } from "../../shared/schemas";
import { isBackgroundLaunch, isTerminalBashStatus, isTrackedBackground, launchKey, launchNumber, legacyEntryKeys, parseSpawnStateFile, totalDurationSecs } from "../../shared/schemas";
import { openLogOverlay } from "../../shared/log_overlay";
import { bashOutcome } from "../../shared/task_outcome";
import {
  openTaskPanel,
  hasTaskPanelUI,
  showTaskText,
  type PanelCommandContext,
  type SelectablePanelColumn,
} from "../../shared/selectable_panel";
import { formatDurationSecs, renderTable } from "../../shared/ui";

/** One launch of a spawn: the unit that is owed, delivered and consumed. */
type LaunchRef = { id: string; n: number };
/** A continued spawn can still owe an earlier launch. */
type ChildScan = { rows: SpawnStateFile[]; moved: LaunchRef[] };
type ChildDiscovery = ChildScan & { revision: number };
type NotificationFields = {
  id: string;
  /** What consumption names: the launch key of a spawn, the bash ID of a task. */
  workId: string;
  status: string;
  label: string;
  duration: string;
  exitCode?: number;
  error?: string;
};
// A spawn's report path comes from its parsed state, so the launch it names is the one read.
type SpawnNotificationItem = NotificationFields & {
  kind: "spawn"; reportPath: string; usageLimitPath?: string; n: number; failurePointer?: string;
};
type NotificationItem = SpawnNotificationItem | (NotificationFields & { kind: "bash" });
type NotificationFrame = {
  prefix: string;
  detail: string;
  truncationNotice: string;
  lookup: string;
};
type NotificationCandidate = { item: NotificationItem; mandatoryBytes: number };
type ClearedLaunchesFile = { v: 1; spawn_id: string; updated_at_ms: number; cleared_launches: string[] };
type LegacyClearedSpawnsFile = { v: 1; spawn_id: string; updated_at_ms: number; cleared_spawn_ids: string[] };
/** What delivery reads from Pi: whether a run is active, and what the session holds. */
type Host = Pick<ExtensionContext, "isIdle" | "sessionManager">;
/**
 * Which deliveries the chat's last run allows.
 * - `fresh`: a session just opened, and nothing says its last run was stopped. Tool boundaries only.
 * - `open`: the last run ended normally. Tool boundaries and idle.
 * - `stopped`: a run was interrupted or failed. Nothing.
 * - `prompted`: stopped, and the person has sent a prompt since. Nothing until a run ends normally.
 */
type Gate = "fresh" | "open" | "stopped" | "prompted";
type Delivery = { id: string; workIds: string[] };
type ConsumptionSource = "receipts" | "legacy-receipts" | "observations" | "legacy-observations" | "cleared" | "legacy-cleared";
// Each current file and its legacy (bare-ID, launch 1) predecessor are separate sources, as in core's
// read_pi_consumption_state: a damaged one must not drop the other's ids.
const CONSUMPTION_SOURCES: readonly ConsumptionSource[] = ["receipts", "legacy-receipts", "observations", "legacy-observations", "cleared", "legacy-cleared"];
const POLL_MS = 500;
const FULL_RECONCILE_MS = 30_000;
const MAX_REPORT_BYTES = 64 * 1024;
const MAX_NOTIFICATION_BYTES = 64 * 1024;
const MAX_NOTIFICATION_MEMBERS = 32;
const DELIVERY_TYPE = "meridian-spawn-watch";
const NOTIFICATION_SEPARATOR = "\n\n";

/** One session's deliveries: durable rows are obligations; the outstanding claim is only mechanics. */
export class SpawnWatchRuntime {
  private readonly currentSpawnId = currentSpawnIdFromEnv();
  private readonly parentIds = owedParentIdsFromEnv(this.currentSpawnId);
  private readonly spawnsDir = resolveSpawnsDir();
  private readonly bashDir = resolvePiBashDir(this.currentSpawnId);
  private readonly bashRecordsPath = resolveBashRecordsPath(this.currentSpawnId);
  private readonly clearedPath = resolveClearedLaunchesPath(this.currentSpawnId);
  private readonly receiptsPath = resolveDeliveryReceiptsPath(this.currentSpawnId);
  private readonly spawnDir = path.join(this.spawnsDir, this.currentSpawnId);
  private gate: Gate = "fresh";
  private host: Host | null = null;
  private readonly prompt = new PromptInFlight();
  private endedNormally = false;
  /** Handed to Pi, and not yet known to be in the session or dropped. */
  private outstanding: Delivery | null = null;
  private candidates = new Map<string, LaunchRef>();
  /** Damaged consumption sources already reported, so a skip logs once. */
  private readonly skippedSources = new Set<string>();
  private watchers: FSWatcher[] = [];
  private polling: NodeJS.Timeout | null = null;
  private reconciliation: NodeJS.Timeout | null = null;
  private running = false;
  /** Moves whenever a run starts or ends, so a collection never outlives the moment it began in. */
  private generation = 0;
  private discoveryRevision = 1;
  private reconciledRevision = 0;
  private drainTail: Promise<void> = Promise.resolve();
  private idleRequest: Promise<void> | null = null;

  constructor(private readonly pi: ExtensionAPI) {}

  /**
   * A session opened, or this extension was reloaded in it. How its last run ended is in the
   * session: Pi saves an assistant message that says so when a run is interrupted or fails.
   */
  sessionOpened(host: Host): void {
    const last = host.sessionManager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant");
    const reply = last?.type === "message" && last.message.role === "assistant" ? last.message : undefined;
    this.gate = reply && wasStopped(reply) ? "stopped" : "fresh";
    this.start();
  }

  /** The person, or another extension, sent a prompt. */
  inputReceived(event: InputEvent): void {
    this.prompt.inputReceived(event);
    // A prompt sent during a run joins it. One sent while idle counts when it starts a run.
    if (event.streamingBehavior) this.runPromptedBy(event.source);
  }

  runStarted(): void {
    this.generation++;
    this.runPromptedBy(this.prompt.runStarted());
    this.endedNormally = false;
  }

  private runPromptedBy(source: InputEvent["source"] | undefined): void {
    if (this.gate === "stopped" && source && source !== "extension") this.gate = "prompted";
  }

  /** A retry or compaction can follow, so this only notes how the attempt ended. */
  attemptEnded(messages: readonly { role: string; stopReason?: string }[]): void {
    const reply = messages.findLast((message) => message.role === "assistant");
    this.endedNormally = reply !== undefined && !wasStopped(reply);
  }

  autoCompactionCancelled(): void {
    // Esc here leaves both the completed reply and agent_settled.aborted=false.
    this.endedNormally = false;
  }

  /** The run is over: Pi will not retry, compact or continue it. */
  async runSettled(aborted: boolean, host: Host): Promise<void> {
    this.generation++;
    this.host = host;
    // Before any await: the person's next prompt can arrive while the receipt is written.
    const normal = !aborted && this.endedNormally;
    if (!normal) this.gate = "stopped";
    else if (this.gate !== "stopped") this.gate = "open";
    await this.confirmArrival(host);
    if (!normal) return;
    // Pi empties its queue before a run ends normally, so what is still missing was dropped.
    this.outstanding = null;
    this.requestIdleDelivery();
  }

  start(): void {
    if (this.running) return;
    this.running = true;
    mkdirSync(this.spawnsDir, { recursive: true });
    mkdirSync(this.bashDir, { recursive: true });
    const watched: Array<[string, (filename: string | null) => void]> = [
      [this.spawnsDir, () => { this.discoveryRevision++; this.requestIdleDelivery(); }],
      [this.bashDir, () => this.requestIdleDelivery()],
      // The directory also holds frequently rewritten spawn files (state, logs); only the
      // observation files are read here.
      [this.spawnDir, (filename) => { if (filename === null || filename === "observed-launches.json" || filename === "observed-spawns.json") this.requestIdleDelivery(); }],
    ];
    for (const [dir, onChange] of watched) {
      if (!existsSync(dir)) continue; // no spawn directory outside a Meridian launch; the idle poll still covers it
      try {
        const watcher = watch(dir, { recursive: false }, (_event, filename) => onChange(filename));
        watcher.on("error", (error) => { this.logWarning(error); watcher.close(); });
        watcher.unref(); this.watchers.push(watcher);
      } catch (error) { this.logWarning(error); }
    }
    this.polling = setInterval(() => this.requestIdleDelivery(), POLL_MS);
    this.polling.unref();
    // The root watcher can miss events, including state publication after a new
    // directory event. A slow full reconciliation bounds that discovery delay.
    this.reconciliation = setInterval(() => {
      this.discoveryRevision++;
      this.requestIdleDelivery();
    }, FULL_RECONCILE_MS);
    this.reconciliation.unref();
    this.requestIdleDelivery();
  }

  stop(): void {
    this.running = false;
    this.generation++;
    this.host = null;
    for (const watcher of this.watchers) watcher.close();
    this.watchers = [];
    if (this.polling) clearInterval(this.polling);
    if (this.reconciliation) clearInterval(this.reconciliation);
    this.polling = null; this.reconciliation = null;
  }

  private requestIdleDelivery(): void {
    if (!this.running || this.idleRequest || !this.mayDeliver("followUp")) return;
    const generation = this.generation;
    const request = this.enqueueCollector("followUp", generation, undefined,
      this.discoveryRevision !== this.reconciledRevision);
    this.idleRequest = request;
    void request.catch(async (error) => {
      if (this.running && generation === this.generation) await this.recordFault("scan", error);
    }).finally(() => {
      if (this.idleRequest === request) this.idleRequest = null;
    });
  }

  async deliverAtBoundary(host: Host, signal?: AbortSignal): Promise<void> {
    this.host = host;
    if (!this.running || signal?.aborted || !this.mayDeliver("steer")) return;
    const generation = this.generation;
    try {
      // Tool completion can create a child whose root event was missed. Always
      // rebuild candidate discovery at this awaited native boundary.
      await this.enqueueCollector("steer", generation, signal, true);
    } catch (error) {
      if (this.running && generation === this.generation) await this.recordFault("scan", error);
    }
  }

  async rows(): Promise<SpawnStateFile[]> {
    const cleared = await this.readClearedUnion();
    return (await this.discoverChildStates()).rows.filter((row) => row.terminal === null || !cleared.has(launchKey(row.id, launchNumber(row))));
  }

  async clearFinished(): Promise<number> {
    // Hide whatever any owned parent already cleared; only this spawn's file is written.
    const hidden = await this.readClearedUnion();
    const terminal = (await this.discoverChildStates()).rows
      .filter((row) => row.terminal !== null && !hidden.has(launchKey(row.id, launchNumber(row))));
    if (terminal.length) {
      const cleared = await this.readCleared();
      for (const row of terminal) cleared.add(launchKey(row.id, launchNumber(row)));
      await writeJsonAtomic(this.clearedPath, {
        v: 1, spawn_id: this.currentSpawnId, updated_at_ms: Date.now(), cleared_launches: [...cleared].sort(),
      });
    }
    this.requestIdleDelivery();
    return terminal.length;
  }

  /**
   * Write the outstanding delivery's receipt once Pi has it in the session. Pi's message events
   * come before it saves the message, so they do not prove arrival; the session's entries do.
   */
  async confirmArrival(host: Host): Promise<void> {
    const delivery = this.outstanding;
    if (!delivery || !arrivedDeliveries(host).some(({ id }) => id === delivery.id)) return;
    await this.writeReceipt(delivery);
    this.outstanding = null;
  }

  /** On failure the work stays unconsumed; the collector finds it in the session and writes again. */
  private async writeReceipt({ id, workIds }: Delivery): Promise<void> {
    try {
      await admitDelivery(id, workIds, this.currentSpawnId, this.receiptsPath);
      await this.clearFault("admission");
    } catch (error) { await this.recordFault("admission", error); }
  }

  private enqueueCollector(
    deliverAs: "steer" | "followUp",
    generation: number,
    signal: AbortSignal | undefined,
    discover: boolean,
  ): Promise<void> {
    const run = this.drainTail.then(async () => {
      const completed = await this.collectAndPublish(deliverAs, generation, signal, discover);
      if (completed && this.requestIsCurrent(generation, signal)
          && this.discoveryRevision === this.reconciledRevision) await this.clearFault("scan");
    });
    this.drainTail = run.catch(() => undefined);
    return run;
  }

  private requestIsCurrent(generation: number, signal?: AbortSignal): boolean {
    return this.running && this.generation === generation && !signal?.aborted;
  }

  private canContinue(deliverAs: "steer" | "followUp", generation: number, signal?: AbortSignal): boolean {
    return this.requestIsCurrent(generation, signal) && this.mayDeliver(deliverAs);
  }

  /** The whole rule for when a delivery may be handed to Pi. */
  private mayDeliver(deliverAs: "steer" | "followUp"): boolean {
    if (!this.host || this.outstanding) return false;
    if (deliverAs === "steer") return this.gate === "fresh" || this.gate === "open";
    return this.gate === "open" && this.prompt.msLeft() === 0 && this.host.isIdle();
  }

  /**
   * Drop what the session already holds: Pi died before the receipt was written, or the write
   * failed. Its receipt is written now.
   */
  private async withoutArrived(items: NotificationItem[]): Promise<NotificationItem[]> {
    if (!items.length || !this.host) return items;
    const owed = new Set(items.map((item) => item.workId));
    const missing = arrivedDeliveries(this.host).filter(({ workIds }) => workIds.some((id) => owed.has(id)));
    for (const delivery of missing) await this.writeReceipt(delivery);
    const inSession = new Set(missing.flatMap(({ workIds }) => workIds));
    return items.filter((item) => !inSession.has(item.workId));
  }

  private async collectEligible(scan: ChildScan): Promise<NotificationItem[]> {
    // Only a background child is owed back; a launcher that waited saw its result.
    // Mirrors core's `spawn_ownership.is_owed_child`.
    const owedStates = scan.rows.filter(isBackgroundLaunch);
    // This spawn's own sources are always read: Bash records belong to it, and they
    // decide whether any child still needs the wider union.
    const [bash, own] = await Promise.all([this.readBash(), this.readConsumption([this.currentSpawnId])]);
    const open = (key: string, consumed: Set<string>, reserved: Set<string>) =>
      !consumed.has(key) && !reserved.has(key);
    const undecided = owedStates.some((row) => row.terminal !== null
      && open(launchKey(row.id, launchNumber(row)), own.consumed, own.reserved))
      || scan.moved.some((ref) => open(launchKey(ref.id, ref.n), own.consumed, own.reserved));
    // Every owned generation's consumption only decides a terminal candidate this
    // spawn's own sources leave open, so an idle tick stays proportional to what
    // is owed rather than to the chat's whole history.
    const { consumed, reserved } = undecided && this.parentIds.size > 1
      ? await this.readConsumption(this.parentIds) : own;
    const correlated = new Set(owedStates.map((row) => row.originating_bash_id).filter((id): id is string => !!id));
    const eligible: NotificationItem[] = [];
    const push = (row: SpawnStateFile): void => {
      if (row.terminal === null) return;
      eligible.push({
        id: row.id, workId: launchKey(row.id, launchNumber(row)), n: launchNumber(row), kind: "spawn",
        status: row.status, reportPath: resolveReportPath(row),
        usageLimitPath: row.status === "failed" ? resolveUsageLimitPath(row) : undefined,
        label: `${row.agent ?? "spawn"}${row.model ? ` (${row.model})` : ""}`,
        duration: formatDurationSecs(totalDurationSecs(row)),
        exitCode: row.terminal.exit_code,
        error: row.terminal.error ?? undefined,
        failurePointer: failurePointer(row),
      });
    };
    for (const row of owedStates) {
      const key = launchKey(row.id, launchNumber(row));
      // Consumption only grows, so a consumed terminal launch can never become owed
      // again and need not be reread on every idle tick.
      if (row.terminal !== null && consumed.has(key)) this.candidates.delete(key);
      if (open(key, consumed, reserved)) push(row);
    }
    // A launch the spawn moved past: its row is the archive, which is terminal by construction.
    for (const ref of scan.moved) {
      const key = launchKey(ref.id, ref.n);
      if (consumed.has(key)) { this.candidates.delete(key); continue; }
      if (!open(key, consumed, reserved)) continue;
      const archived = await this.readArchivedRow(ref);
      if (archived && isBackgroundLaunch(archived)) push(archived);
    }
    for (const record of Object.values(bash.records)) {
      const outcome = bashOutcome(record);
      if (isTrackedBackground(record) && isTerminalBashStatus(record.status)
          && record.notification_consumed_at_ms == null && !correlated.has(record.bash_id)
          && !consumed.has(record.bash_id)) eligible.push({
        id: record.bash_id, workId: record.bash_id, kind: "bash", status: outcome.status, label: record.command,
        duration: formatDurationSecs(((record.ended_at_ms ?? Date.now()) - record.started_at_ms) / 1000),
        exitCode: outcome.exit_code ?? undefined, error: outcome.error,
      });
    }
    return eligible;
  }

  /** Launch `ref`'s archived row, if it names this launch and a parent this session owns. */
  private async readArchivedRow(ref: LaunchRef): Promise<SpawnStateFile | undefined> {
    const value = await readPrivateJson(resolveLaunchArchivePath(ref.id, ref.n));
    if (value === undefined) return undefined;
    const row = parseSpawnStateFile(value);
    if (!row || row.id !== ref.id || launchNumber(row) !== ref.n) throw Error(`invalid launch archive: ${ref.id}:${ref.n}`);
    return row.parent_id && this.parentIds.has(row.parent_id) && row.terminal !== null ? row : undefined;
  }

  private async collectAndPublish(
    deliverAs: "steer" | "followUp",
    generation: number,
    signal: AbortSignal | undefined,
    discover: boolean,
  ): Promise<boolean> {
    if (!this.canContinue(deliverAs, generation, signal)) return false;
    const mayRead = () => this.canContinue(deliverAs, generation, signal);
    const discovered = discover ? await this.discoverChildStates(mayRead) : undefined;
    const initialScan = discovered ?? await this.readCandidateStates(this.candidates.values(), mayRead);
    if (!this.canContinue(deliverAs, generation, signal)) return false;
    const initial = await this.withoutArrived(await this.collectEligible(initialScan));
    if (!this.canContinue(deliverAs, generation, signal)) return false;
    if (!initial.length) return true;

    // Fix membership before report I/O. The worst-case fixed frames reserve every
    // selected outcome and lookup even when an earlier optional detail is huge.
    const candidates: NotificationCandidate[] = [];
    let mandatoryBytes = 0;
    for (const item of initial) {
      if (candidates.length >= MAX_NOTIFICATION_MEMBERS) break;
      const separatorBytes = candidates.length ? Buffer.byteLength(NOTIFICATION_SEPARATOR) : 0;
      const itemMandatoryBytes = mandatoryNotificationBytes(item);
      if (mandatoryBytes + separatorBytes + itemMandatoryBytes > MAX_NOTIFICATION_BYTES) break;
      candidates.push({ item, mandatoryBytes: itemMandatoryBytes });
      mandatoryBytes += separatorBytes + itemMandatoryBytes;
    }
    if (!candidates.length) return true;

    const selected: Array<{ item: NotificationItem; content: string }> = [];
    const separatorBytes = Buffer.byteLength(NOTIFICATION_SEPARATOR);
    let renderedBytes = 0;
    let remainingMandatoryBytes = candidates.reduce((total, candidate) => total + candidate.mandatoryBytes, 0);
    for (const [index, candidate] of candidates.entries()) {
      if (!this.canContinue(deliverAs, generation, signal)) break;
      const leadingSeparatorBytes = index ? separatorBytes : 0;
      remainingMandatoryBytes -= candidate.mandatoryBytes;
      const remainingCandidates = candidates.length - index;
      const remainingSeparatorBytes = (remainingCandidates - 1) * separatorBytes;
      const optionalBytes = MAX_NOTIFICATION_BYTES - renderedBytes - leadingSeparatorBytes
        - candidate.mandatoryBytes - remainingMandatoryBytes - remainingSeparatorBytes;
      // Split currently available detail space fairly. If this member is short,
      // renderedBytes carries the unused share forward to the remaining members.
      const maxBytes = candidate.mandatoryBytes + Math.floor(optionalBytes / remainingCandidates);
      const { item } = candidate;
      const content = item.kind === "spawn"
        ? await this.renderSpawnNotification(item, maxBytes)
        : formatBashNotification(item, maxBytes);
      if (!content) throw Error(`notification mandatory frame exceeded reservation: ${item.id}`);
      selected.push({ item, content });
      renderedBytes += leadingSeparatorBytes + Buffer.byteLength(content);
    }
    if (!this.canContinue(deliverAs, generation, signal)) return false;
    if (!selected.length) return true;

    // A cache miss cannot prove that a completed launcher has no child. Discover
    // after observing Bash terminal, so missed root events cannot split the
    // launcher's obligation from its already-published canonical child.
    const correlation = selected.some(({ item }) => item.kind === "bash")
      ? await this.discoverChildStates(mayRead) : undefined;
    const freshScan = correlation
      ?? await this.readCandidateStates(selected.flatMap(({ item }) =>
        item.kind === "spawn" ? [{ id: item.id, n: item.n }] : []), mayRead);
    if (!this.canContinue(deliverAs, generation, signal)) return false;

    // Revalidate the selected launches, not a hint cache another discovery may have
    // superseded. Observe the same idle generation around the final snapshot.
    const fresh = await this.collectEligible(freshScan);
    if (!this.canContinue(deliverAs, generation, signal)) return false;

    // This collector is deliberately finite. Work that arrived after the first
    // snapshot stays owed; initially selected work that changed is deferred.
    const freshItems = new Map(fresh.map((item) => [notificationKey(item), item]));
    // Only this scan's current committed snapshot can prove no child exists.
    // No await follows this check through claim/send; superseded Bash stays owed.
    const canPublishBash = correlation !== undefined
      && correlation.revision === this.discoveryRevision
      && correlation.revision === this.reconciledRevision;
    const batch = selected.filter(({ item }) => {
      const current = freshItems.get(notificationKey(item));
      return current !== undefined && sameNotification(item, current)
        && (item.kind !== "bash" || canPublishBash);
    });
    if (!batch.length) return true;

    const content = batch.map(({ content: memberContent }) => memberContent).join(NOTIFICATION_SEPARATOR);
    if (!this.canContinue(deliverAs, generation, signal) || !content) return false;

    const deliveryId = randomUUID();
    const workIds = batch.map(({ item }) => item.workId);
    this.outstanding = { id: deliveryId, workIds };
    try {
      this.pi.sendMessage({ customType: DELIVERY_TYPE, content, display: true,
        details: { delivery_id: deliveryId, work_ids: workIds } },
        { triggerTurn: true, deliverAs });
    } catch (error) {
      this.outstanding = null;
      throw error;
    }
    return true;
  }

  private async renderSpawnNotification(item: SpawnNotificationItem, maxBytes: number): Promise<string | undefined> {
    const reportPath = item.reportPath;
    const report = await readBoundedReport(reportPath);
    const usageLimit = item.usageLimitPath ? await readUsageLimitMessage(item.usageLimitPath) : undefined;
    const frame = spawnNotificationFrame(item, report.text, usageLimit);
    if (report.truncated) frame.truncationNotice = spawnReportTruncationNotice(item.id);
    return renderNotificationFrame(frame, maxBytes);
  }

  private async readBash(): Promise<BashRecordsFile> {
    return readBashRecords(this.currentSpawnId, this.bashRecordsPath);
  }

  /**
   * Union the consumption sources of the given parents, as core's
   * `owed_consumed_ids` does. Writes stay on the current spawn: its receipts, its
   * cleared file, its fault file.
   */
  private async readConsumption(
    parents: Iterable<string>,
  ): Promise<{ consumed: Set<string>; reserved: Set<string> }> {
    const targets = [...new Set(parents)].sort();
    const sources = await Promise.all(targets.flatMap((parentId) =>
      CONSUMPTION_SOURCES.map((source) => this.readConsumptionSource(parentId, source))));
    const consumed = new Set<string>();
    const leases: WaitReservation[] = [];
    for (const result of sources) {
      if (!result) continue;
      for (const id of result.consumed) consumed.add(id);
      leases.push(...result.leases);
    }
    return { consumed, reserved: await reservedLaunchKeys(leases) };
  }

  /**
   * Read one source for one parent. A damaged file from an older generation is
   * logged once and skipped, as core's `owed_consumed_ids` skips each source; this
   * spawn's own files stay fail-closed so unknown evidence cannot publish.
   *
   * IDs come back as ledger keys: a legacy file's bare entry is a bash task as written
   * and a spawn's launch 1 (`legacyEntryKeys`).
   */
  private async readConsumptionSource(
    parentId: string,
    source: ConsumptionSource,
  ): Promise<{ consumed: readonly string[]; leases: readonly WaitReservation[] } | undefined> {
    try {
      switch (source) {
        case "receipts":
          return { consumed: [...admittedWorkIds(await readDeliveryReceipts(parentId))], leases: [] };
        case "legacy-receipts":
          return { consumed: [...admittedWorkIds(await readLegacyDeliveryReceipts(parentId))].flatMap(legacyEntryKeys), leases: [] };
        case "observations":
        case "legacy-observations": {
          const observed = source === "observations"
            ? await readCurrentObservations(parentId) : await readLegacyObservations(parentId);
          return { consumed: observed.observed_launches, leases: Object.values(observed.wait_reservations ?? {}) };
        }
        case "cleared":
          return { consumed: [...await this.readCleared(parentId)], leases: [] };
        case "legacy-cleared":
          return { consumed: [...await this.readLegacyCleared(parentId)].flatMap(legacyEntryKeys), leases: [] };
      }
    } catch (error) {
      if (parentId === this.currentSpawnId) throw error;
      const key = `${parentId}:${source}`;
      if (!this.skippedSources.has(key)) {
        this.skippedSources.add(key);
        this.logWarning(`skipping ${source} for ${parentId}: ${String(error)}`);
      }
      return undefined;
    }
  }

  /** Cleared launch keys across every owned parent, as `/spawn` hides them. */
  private async readClearedUnion(): Promise<Set<string>> {
    const cleared = new Set<string>();
    for (const parentId of [...this.parentIds].sort()) {
      for (const source of ["cleared", "legacy-cleared"] as const) {
        for (const key of (await this.readConsumptionSource(parentId, source))?.consumed ?? []) cleared.add(key);
      }
    }
    return cleared;
  }

  private async readCleared(spawnId = this.currentSpawnId): Promise<Set<string>> {
    const value = await readPrivateJson(
      spawnId === this.currentSpawnId ? this.clearedPath : resolveClearedLaunchesPath(spawnId),
    );
    if (value === undefined) return new Set();
    const file = value as ClearedLaunchesFile;
    if (file.v !== 1 || file.spawn_id !== spawnId || !Array.isArray(file.cleared_launches)
      || !Number.isFinite(file.updated_at_ms)
      || !file.cleared_launches.every((id) => typeof id === "string")) throw Error("invalid cleared launch evidence");
    return new Set(file.cleared_launches);
  }

  /** Older builds' `cleared-spawns.json`: bare spawn IDs, read-only. */
  private async readLegacyCleared(spawnId: string): Promise<Set<string>> {
    const value = await readPrivateJson(resolveLegacyClearedSpawnsPath(spawnId));
    if (value === undefined) return new Set();
    const file = value as LegacyClearedSpawnsFile;
    if (file.v !== 1 || file.spawn_id !== spawnId || !Array.isArray(file.cleared_spawn_ids)
      || !Number.isFinite(file.updated_at_ms)
      || !file.cleared_spawn_ids.every((id) => typeof id === "string")) throw Error("invalid cleared spawn evidence");
    return new Set(file.cleared_spawn_ids);
  }

  private async discoverChildStates(mayRead: () => boolean = () => true): Promise<ChildDiscovery> {
    // Starting every attempt makes failure sticky even when a root event was
    // missed. Only the newest still-current attempt may publish its candidates;
    // events or overlapping discoveries leave another full scan owed.
    const revision = ++this.discoveryRevision;
    try {
      const candidates = new Map<string, LaunchRef>();
      const scan: ChildScan = { rows: [], moved: [] };
      if (existsSync(this.spawnsDir)) {
        for (const name of (await readdir(this.spawnsDir)).sort()) {
          if (!mayRead()) break;
          if (!name.startsWith("p")) continue;
          const value = await readPrivateJson(path.join(this.spawnsDir, name, "state.json"));
          if (value === undefined) continue;
          this.addScanned(name, value, scan, candidates);
        }
      }
      if (mayRead() && this.discoveryRevision === revision) {
        this.candidates = candidates;
        this.reconciledRevision = revision;
      }
      return { ...scan, revision };
    } catch (error) {
      // A concurrent successful scan must not make a later observed failure look
      // clean merely because that failing attempt started first.
      this.discoveryRevision++;
      throw error;
    }
  }

  /**
   * Reread the state of every spawn named by `refs`: a spawn whose `launch.n` moved shows up
   * under its new launch, and the launches it moved past are found through `owed_launches`.
   */
  private async readCandidateStates(refs: Iterable<LaunchRef>, mayRead: () => boolean): Promise<ChildScan> {
    const scan: ChildScan = { rows: [], moved: [] };
    for (const name of [...new Set([...refs].map((ref) => ref.id))].sort()) {
      if (!mayRead()) break;
      const value = await readPrivateJson(path.join(this.spawnsDir, name, "state.json"));
      for (const [key, ref] of this.candidates) if (ref.id === name) this.candidates.delete(key);
      if (value === undefined) continue;
      this.addScanned(name, value, scan, this.candidates);
    }
    return scan;
  }

  /** Add one spawn's state to a scan: its current row if this session owns it, and its owed launches. */
  private addScanned(name: string, value: unknown, scan: ChildScan, candidates: Map<string, LaunchRef>): void {
    const { state, moved } = this.parseOwnedChild(name, value);
    if (state) {
      scan.rows.push(state);
      if (isBackgroundLaunch(state)) {
        const ref = { id: name, n: launchNumber(state) };
        candidates.set(launchKey(ref.id, ref.n), ref);
      }
    }
    for (const ref of moved) {
      scan.moved.push(ref);
      candidates.set(launchKey(ref.id, ref.n), ref);
    }
  }

  private parseOwnedChild(name: string, value: unknown): { state?: SpawnStateFile; moved: LaunchRef[] } {
    // A definitively foreign row cannot affect this session's obligations. A launch it moved
    // past can still be owed to us after the spawn went to another parent, so look at
    // `owed_launches` before deciding. Unknown membership and malformed own-child evidence
    // still fail closed.
    const ours = (parent: unknown): boolean => typeof parent === "string" && this.parentIds.has(parent);
    const loose = value as { id?: unknown; parent_id?: unknown; owed_launches?: unknown } | null;
    const owedAtAll = Array.isArray(loose?.owed_launches) && loose.owed_launches.some((entry: { parent_id?: unknown }) => ours(entry?.parent_id));
    if (value && typeof value === "object" && loose?.id === name
        && "parent_id" in value && (loose.parent_id === null || typeof loose.parent_id === "string")
        && (loose.parent_id === null || !ours(loose.parent_id)) && !owedAtAll) return { moved: [] };
    const state = parseSpawnStateFile(value);
    if (!state || state.id !== name) throw Error(`invalid spawn state: ${name}`);
    const moved = (state.owed_launches ?? [])
      .filter((entry) => this.parentIds.has(entry.parent_id))
      .map((entry) => ({ id: name, n: entry.n }));
    return { state: state.parent_id && this.parentIds.has(state.parent_id) ? state : undefined, moved };
  }

  private logWarning(error: unknown): void {
    process.stderr.write(`[meridian-spawn-watch] ${String(error)}\n`);
  }

  private async recordFault(operation: "scan" | "admission", error: unknown): Promise<void> {
    this.logWarning(error);
    try { await writeJsonAtomic(path.join(this.bashDir, "delivery-fault.json"), {
      v: 1, spawn_id: this.currentSpawnId, operation, error: String(error),
    }); } catch (writeError) { this.logWarning(writeError); }
  }

  private async clearFault(operation: "scan" | "admission"): Promise<void> {
    const file = path.join(this.bashDir, "delivery-fault.json");
    const value = await readPrivateJson(file) as { operation?: unknown; error?: unknown } | undefined;
    if (!value || !value.error || value.operation !== operation) return;
    await writeJsonAtomic(file, { v: 1, spawn_id: this.currentSpawnId, operation: null, error: null });
  }
}

function wasStopped(reply: { stopReason?: string }): boolean {
  return reply.stopReason === "error" || reply.stopReason === "aborted";
}

/** Every delivery the session holds, on any branch. */
function arrivedDeliveries(host: Host): Delivery[] {
  return host.sessionManager.getEntries().flatMap((entry) => {
    if (entry.type !== "custom_message" || entry.customType !== DELIVERY_TYPE) return [];
    const details = entry.details as { delivery_id?: unknown; work_ids?: unknown } | undefined;
    const workIds = details?.work_ids;
    return typeof details?.delivery_id === "string" && Array.isArray(workIds)
      && workIds.every((id): id is string => typeof id === "string")
      ? [{ id: details.delivery_id, workIds }] : [];
  });
}

// The file holds the line ready to print (``state/usage_limit.py``). An unreadable one drops the
// line, never the notice.
async function readUsageLimitMessage(file: string): Promise<string | undefined> {
  try {
    const value = JSON.parse(await readFile(file, "utf8")) as
      { v?: unknown; limit?: { message?: unknown } } | null;
    return value?.v === 1 && typeof value.limit?.message === "string" ? value.limit.message : undefined;
  } catch { return undefined; }
}

async function readBoundedReport(reportPath: string): Promise<{ text: string | null; truncated: boolean }> {
  let report;
  try { report = await open(reportPath, "r"); }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return { text: null, truncated: false };
    throw error;
  }
  try {
    const buffer = Buffer.alloc(MAX_REPORT_BYTES + 1);
    let bytesRead = 0;
    while (bytesRead < buffer.length) {
      const chunk = await report.read(buffer, bytesRead, buffer.length - bytesRead, null);
      if (chunk.bytesRead === 0) break;
      bytesRead += chunk.bytesRead;
    }
    return {
      text: buffer.subarray(0, Math.min(bytesRead, MAX_REPORT_BYTES)).toString("utf8").trim() || null,
      truncated: bytesRead > MAX_REPORT_BYTES,
    };
  } finally {
    await report.close();
  }
}

// Same line as SpawnDetailOutput.failure_pointer in ops/spawn/models.py; this extension renders
// from the spawn row, not the CLI, so the wording lives in both.
function failurePointer(row: SpawnStateFile): string | undefined {
  const agent = row.agent?.trim();
  if (!agent || (row.status !== "failed" && row.status !== "timed_out")) return undefined;
  return `If the model or its harness is the problem (quota, outage, sign-in, won't start): meridian spawn subagents ${agent}`;
}

function notificationKey(item: NotificationItem): string {
  return `${item.kind}:${item.workId}`;
}

function sameNotification(left: NotificationItem, right: NotificationItem): boolean {
  return left.kind === right.kind && left.id === right.id && left.status === right.status
    && left.label === right.label && left.duration === right.duration
    && left.exitCode === right.exitCode && left.error === right.error;
}

function notificationOutcome(item: NotificationItem): string {
  const code = item.exitCode === undefined ? "" : `exit ${item.exitCode}, `;
  // A diagnostic can be optional; the fact that the result has an error cannot.
  return `${code}${item.duration}${item.error === undefined ? "" : "; result error"}`;
}

function spawnNotificationFrame(
  item: SpawnNotificationItem, report: string | null, usageLimit?: string,
): NotificationFrame {
  const details = [`Worker: ${item.label}`];
  if (item.error) details.push(`Failure: ${item.error}`);
  if (usageLimit) {
    details.push(`Usage limit: ${usageLimit}`, `To continue this spawn: meridian spawn --continue ${item.id} -p "continue"`);
  }
  if (item.failurePointer) details.push(item.failurePointer);
  details.push("", report || "No durable report content was published.");
  return {
    prefix: `${item.id} ${item.status} (${notificationOutcome(item)})`,
    detail: details.join("\n"),
    truncationNotice: `[Optional spawn details truncated to fit ${MAX_NOTIFICATION_BYTES} UTF-8 bytes.]`,
    lookup: `Full report: meridian spawn report show ${item.id}\nTranscript: meridian session log ${item.id}`,
  };
}

function spawnReportTruncationNotice(id: string): string {
  return [
    `[Report truncated after ${MAX_REPORT_BYTES} bytes; full report: meridian spawn report show ${id}]`,
    `[Optional spawn details truncated to fit ${MAX_NOTIFICATION_BYTES} UTF-8 bytes.]`,
  ].join("\n");
}

function bashNotificationFrame(item: NotificationItem): NotificationFrame {
  return {
    prefix: `Background bash ${item.id} ${item.status} (${notificationOutcome(item)}).`,
    detail: [item.error ? `Failure: ${item.error}` : "", `Command: ${item.label}`].filter(Boolean).join("\n"),
    truncationNotice: `[Optional Bash details truncated to fit ${MAX_NOTIFICATION_BYTES} UTF-8 bytes.]`,
    lookup: `Full output: bash_manage({action: "output", bash_id: "${item.id}"})`,
  };
}

function formatBashNotification(item: NotificationItem, maxBytes: number): string | undefined {
  return renderNotificationFrame(bashNotificationFrame(item), maxBytes);
}

function mandatoryNotificationBytes(item: NotificationItem): number {
  const frame = item.kind === "spawn"
    ? spawnNotificationFrame(item, null)
    : bashNotificationFrame(item);
  if (item.kind === "spawn") {
    frame.truncationNotice = spawnReportTruncationNotice(item.id);
  }
  return Buffer.byteLength(`${frame.prefix}\n\n${frame.truncationNotice}\n${frame.lookup}`);
}

function renderNotificationFrame(frame: NotificationFrame, maxBytes: number): string | undefined {
  const full = `${frame.prefix}\n${frame.detail}\n${frame.lookup}`;
  if (Buffer.byteLength(full) <= maxBytes) return full;
  const detailPrefix = `${frame.prefix}\n`;
  const suffix = `\n${frame.truncationNotice}\n${frame.lookup}`;
  const fixedBytes = Buffer.byteLength(detailPrefix) + Buffer.byteLength(suffix);
  if (fixedBytes > maxBytes) return undefined;
  const detail = truncateUtf8(frame.detail, maxBytes - fixedBytes).trimEnd();
  return `${detailPrefix}${detail}${suffix}`;
}

function truncateUtf8(value: string, maxBytes: number): string {
  const encoded = Buffer.from(value);
  if (encoded.length <= maxBytes) return value;
  let end = maxBytes;
  while (end > 0 && (encoded[end]! & 0xc0) === 0x80) end--;
  return encoded.subarray(0, end).toString("utf8");
}

function formatSpawnStatus(row: SpawnStateFile, theme: Theme): string {
  const status = String(row.status ?? "unknown").toLowerCase();
  const dim = (value: string) => theme.fg("dim", value);
  const success = (value: string) => theme.fg("success", value);
  const error = (value: string) => theme.fg("error", value);
  const warning = (value: string) => theme.fg("warning", value);

  if (row.terminal === null) return success(`● ${status}`);
  if (status === "succeeded") return dim("✓ succeeded");
  if (status === "failed") return error("✗ failed");
  if (status === "cancelled" || status === "canceled") return warning(`✗ ${status}`);
  if (status === "timed_out") return error("✗ timed_out");
  return dim(`✓ ${status}`);
}

function renderSpawnPreview(row: SpawnStateFile, theme: Theme): string[] {
  const dim = (value: string) => theme.fg("dim", value);
  const lines = [
    `${theme.fg("accent", row.id)} ${formatSpawnStatus(row, theme)} ${dim(formatDurationSecs(totalDurationSecs(row)))}`,
    dim(`${row.agent ?? "spawn"}${row.model ? ` · ${row.model}` : ""}`),
  ];
  if (row.originating_bash_id) lines.push(dim(`launched by ${row.originating_bash_id}`));
  if (row.started_at) lines.push(dim(`started ${row.started_at}`));
  if (row.terminal?.finished_at) lines.push(dim(`finished ${row.terminal.finished_at}`));
  return lines;
}

const SPAWN_PANEL_COLUMNS: SelectablePanelColumn<SpawnStateFile>[] = [
  { header: "ID", width: 10, render: (row, theme, selected) => (theme ? (selected ? theme.fg("accent", row.id) : theme.fg("dim", row.id)) : row.id) },
  { header: "STATUS", width: 14, render: (row, theme) => (theme ? formatSpawnStatus(row, theme) : String(row.status ?? "")) },
  { header: "DUR", width: 8, render: (row, theme) => (theme ? theme.fg("dim", formatDurationSecs(totalDurationSecs(row))) : formatDurationSecs(totalDurationSecs(row))), align: "right" },
  { header: "AGENT", width: 16, render: (row) => String(row.agent ?? "") },
  { header: "MODEL", width: 24, render: (row, theme) => (theme ? theme.fg("dim", String(row.model ?? "")) : String(row.model ?? "")) },
  { header: "← BASH", width: 10, render: (row, theme) => (theme ? theme.fg("dim", String(row.originating_bash_id ?? "")) : String(row.originating_bash_id ?? "")) },
];

export default function meridianSpawnWatchExtension(pi: ExtensionAPI): void {
  // Pi refuses a reload during a run and tells the old copy to shut down, so a new copy starts
  // clean: the session's entries say what arrived.
  const runtime = new SpawnWatchRuntime(pi);
  // A session start never makes idle delivery possible: a resumed or reloaded lead's prompt
  // cache is cold, so a turn the user did not ask for re-bills the whole context for a status
  // ping. Watchers and polling may run.
  pi.on?.("session_start", (_event, ctx) => runtime.sessionOpened(ctx));
  // Never await here: Pi says idle until the prompt's run starts, and a run started meanwhile
  // makes Pi refuse the prompt.
  pi.on?.("input", (event) => runtime.inputReceived(event));
  pi.on?.("agent_start", () => runtime.runStarted());
  pi.on?.("agent_end", (event) => runtime.attemptEnded(event.messages));
  pi.on?.("session_compact_failed", (event, ctx) => {
    if (ctx.mode === "tui" && event.aborted && event.reason !== "manual") runtime.autoCompactionCancelled();
  });
  pi.on?.("agent_settled", (event, ctx) => runtime.runSettled(event.aborted, ctx));
  pi.on?.("turn_end", async (event, ctx) => {
    if (event.outcome !== "completed" || event.toolResults.length === 0 || ctx.signal?.aborted) return;
    await runtime.deliverAtBoundary(ctx, ctx.signal);
  });
  // The first event after Pi saves a message it was handed.
  pi.on?.("context", (_event, ctx) => runtime.confirmArrival(ctx));
  pi.on?.("session_shutdown", () => runtime.stop());

  pi.registerCommand("spawn", {
    description: "List Meridian spawns correlated to this Pi session.",
    handler: async (_args, ctx) => {
      const loadRows = async (): Promise<SpawnStateFile[]> => runtime.rows();

      if (!hasTaskPanelUI(ctx)) {
        const rows = await loadRows();
        const text = rows.length ? renderTable(SPAWN_PANEL_COLUMNS, rows, 100).join("\n") : "No correlated Meridian spawns.";
        showTaskText(ctx, text);
        return;
      }

      await openTaskPanel(ctx as PanelCommandContext, {
        title: "Meridian /spawn — correlated spawns",
        columns: SPAWN_PANEL_COLUMNS,
        loadRows,
        getRowId: (row) => row.id,
        renderPreview: renderSpawnPreview,
        emptyMessage: "No correlated Meridian spawns.",
        footer: "enter logs · c clear · j/k select · r refresh · q close",
        onClear: async () => {
          const cleared = await runtime.clearFinished();
          ctx.ui?.notify?.(`cleared ${cleared} finished spawn(s)`, "info");
        },
        onEnter: async (row) => {
          await openLogOverlay(ctx as PanelCommandContext, {
            title: `Spawn log ${row.id}`,
            initialFollow: row.terminal === null,
            refreshIntervalMs: 2000,
            streams: [
              {
                id: "log",
                label: "log",
                loadText: async () => {
                  const result = await runMeridianCommand(["session", "log", row.id], 15_000);
                  const text = (result.stdout || result.stderr).trimEnd();
                  if (text) return text;
                  const showResult = await runMeridianCommand(["spawn", "show", "--no-observe", row.id], 15_000);
                  return (showResult.stdout || showResult.stderr).trimEnd() || `No output for ${row.id}`;
                },
              },
            ],
          });
        },
      });
    },
  });

  pi.registerCommand("spawn:clear", {
    description: "Clear finished correlated Meridian spawns from /spawn.",
    handler: async (_args, ctx) => {
      const cleared = await runtime.clearFinished();
      ctx.ui.notify(`cleared ${cleared} finished spawn(s)`, "info");
    },
  });

  pi.registerCommand("spawn:show", {
    description: "Show a correlated Meridian spawn.",
    handler: async (args, ctx) => {
      const result = await runMeridianCommand(["spawn", "show", "--no-observe", args.trim()], 15_000);
      ctx.ui.notify(result.stdout || result.stderr, result.exitCode === 0 ? "info" : "error");
    },
  });

  pi.registerCommand("spawn:wait", {
    description: "Wait for a correlated Meridian spawn.",
    handler: async (args, ctx) => {
      const result = await runMeridianCommand(["spawn", "wait", "--no-observe", args.trim()], 60_000);
      ctx.ui.notify(result.stdout || result.stderr, result.exitCode === 0 ? "info" : "error");
    },
  });

  pi.registerCommand("spawn:cancel", {
    description: "Cancel a correlated Meridian spawn.",
    handler: async (args, ctx) => {
      const result = await runMeridianCommand(["spawn", "cancel", "--no-observe", args.trim()], 15_000);
      ctx.ui.notify(result.stdout || result.stderr, result.exitCode === 0 ? "info" : "error");
    },
  });

  pi.registerCommand("spawn:log", {
    description: "Show recent log for a correlated Meridian spawn.",
    handler: async (args, ctx) => {
      const result = await runMeridianCommand(["session", "log", args.trim()], 15_000);
      ctx.ui.notify(result.stdout || result.stderr, result.exitCode === 0 ? "info" : "error");
    },
  });
}
