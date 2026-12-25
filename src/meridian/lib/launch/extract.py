from enum import StrEnum
from functools import partial
from pathlib import Path

import structlog
from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import TokenUsage
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.adapter import SpawnExtractor
from meridian.lib.harness.attempt_facts import AttemptFacts
from meridian.lib.harness.cost import estimate_usage_cost
from meridian.lib.harness.extractors.base import AttemptFold
from meridian.lib.launch.report import ExtractedReport, extract_or_fallback_report
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.state.native_identity import NativeKey
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.permission_journal import PermissionJournal
from meridian.lib.state.spawn_report import DurableReportEvidence, classify_durable_report_text
from meridian.lib.state.usage_limit import write_usage_limit


class FinalizeReportKind(StrEnum):
    """Extraction-boundary classification for the persisted final report."""

    ABSENT = "absent"
    DURABLE_COMPLETION = "durable_completion"
    SYNTHETIC_FAILURE = "synthetic_failure"
    PI_FAILURE = "pi_failure"
    CONTROL_FRAME = "control_frame"


class FinalizeExtraction(BaseModel):
    model_config = ConfigDict(frozen=True)

    usage: TokenUsage | None
    harness_session_id: str | None
    report_path: Path | None
    report: ExtractedReport
    output_is_empty: bool
    report_kind: FinalizeReportKind = FinalizeReportKind.ABSENT

    @property
    def durable_report_completion(self) -> bool:
        return self.report_kind is FinalizeReportKind.DURABLE_COMPLETION


def _persist_report(
    *,
    launch: LaunchPaths,
    extracted: ExtractedReport,
    text_capped: bool,
    warnings: list[str],
) -> Path | None:
    if extracted.content is None:
        return None

    target = launch.report
    if extracted.source in {"assistant_message", "failure_reason", "pi_failure"}:
        heading = (
            "# Spawn failed" if extracted.source in {"failure_reason", "pi_failure"} else "# Report"
        )
        wrapped = f"{heading}\n\n{extracted.content.strip()}\n"
        if text_capped and extracted.source == "assistant_message":
            wrapped += "\n[Attempt text was truncated at 1 MiB before report extraction.]\n"
        wrapped += "".join(f"\n[Warning: {warning}]\n" for warning in warnings)
        atomic_write_text(target, wrapped, permissions=PRIVATE_FILE_MODE)
        return target

    # The harness wrote report.md directly; its spawn-local path is authoritative.
    return target


def classify_finalize_report(extracted: ExtractedReport) -> FinalizeReportKind:

    if extracted.source == "failure_reason":
        return FinalizeReportKind.SYNTHETIC_FAILURE
    if extracted.source == "pi_failure":
        return FinalizeReportKind.PI_FAILURE

    evidence = classify_durable_report_text(extracted.content)
    if evidence is DurableReportEvidence.COMPLETION:
        return FinalizeReportKind.DURABLE_COMPLETION
    if evidence is DurableReportEvidence.SYNTHETIC_FAILURE:
        return FinalizeReportKind.SYNTHETIC_FAILURE
    if evidence is DurableReportEvidence.CONTROL_FRAME:
        return FinalizeReportKind.CONTROL_FRAME
    return FinalizeReportKind.ABSENT


def enrich_finalize(
    *,
    extractor: SpawnExtractor,
    facts: AttemptFacts,
    fold: AttemptFold | None = None,
    native_key: NativeKey | None = None,
    launch: LaunchPaths,
    harness_id: HarnessId | str | None = None,
    policy: LaunchPolicySnapshot | None = None,
    failure_reason: str | None = None,
) -> FinalizeExtraction:
    if fold is not None:
        fold.fold_stderr_log(launch.stderr_log)

    if failure_reason is not None and facts.usage_limit is not None:
        write_usage_limit(launch, facts.usage_limit)
    if facts.incomplete:
        structlog.get_logger(__name__).warning("facts_incomplete", spawn_id=str(launch.spawn_id))
    usage = facts.usage
    if usage is not None and usage.total_cost_usd is None and harness_id is not None:
        usage = estimate_usage_cost(
            catalog_row=policy.model_selection_catalog_row if policy is not None else None,
            usage=usage,
            harness_id=str(harness_id),
        )
    harness_session_id = facts.first_session_id
    if facts.permission_denials:
        journal = PermissionJournal(launch)
        for denial in facts.permission_denials:
            journal.record_denial(denial)
    report = extract_or_fallback_report(
        launch,
        facts=facts,
        load_native_text=partial(extractor.read_native_turn, native_key, facts.native_turn_ids)
        if native_key is not None
        else None,
        failure_reason=failure_reason,
    )
    report_path = _persist_report(
        launch=launch,
        extracted=report,
        text_capped=facts.report_text_capped,
        warnings=facts.warnings,
    )

    return FinalizeExtraction(
        usage=usage,
        harness_session_id=harness_session_id,
        report_path=report_path,
        report=report,
        output_is_empty=not (facts.output_seen or (report.content and report.content.strip())),
        report_kind=classify_finalize_report(report),
    )
