"""Pytest hooks copied into the coverage diff's scratch directory."""

import json
import os
from collections.abc import Generator

import pytest
from coverage import Coverage

_cov: Coverage | None = None
_failures: list[str] = []


def pytest_sessionstart(session: pytest.Session) -> None:
    global _cov
    config = os.environ.get("COVERAGE_DIFF_CONFIG")
    # Leave combining to the caller: a worker can exit while another worker
    # or its CLI subprocess is still writing a parallel data file.
    if config is not None and hasattr(session.config, "workerinput"):
        _cov = Coverage(config_file=config)
        _cov.start()
        _cov.switch_context("collection")


@pytest.hookimpl(wrapper=True)
def pytest_runtest_protocol(item: pytest.Item) -> Generator[None, object, object]:
    if _cov is not None:
        _cov.switch_context(item.nodeid)
    try:
        return (yield)
    finally:
        if _cov is not None:
            _cov.switch_context("collection")


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    if report.failed:
        _failures.append(report.nodeid)


def pytest_sessionfinish() -> None:
    if _cov is not None:
        _cov.stop()
        _cov.save()


def pytest_terminal_summary() -> None:
    if _failures:
        print("coverage-diff failures: " + json.dumps(_failures))
