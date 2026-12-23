import logging as std_logging
import sys
import threading
from collections.abc import Callable, Generator, Hashable
from contextlib import contextmanager

import structlog

# The keys warned in the open scope (a command), else in the process: an unscoped loop warns
# once, not per read. Module state, not a ContextVar: a thread the command starts (background
# repairs) gets a fresh context and would warn again what the command already warned.
_PROCESS_WARNING_KEYS: set[Hashable] = set()
_scope_keys: set[Hashable] | None = None
# A launch's main thread and its repair thread load config at the same moment.
_keys_lock = threading.Lock()


@contextmanager
def warning_cache_scope() -> Generator[None]:

    global _scope_keys
    if _scope_keys is not None:
        yield
        return
    _scope_keys = set()
    try:
        yield
    finally:
        _scope_keys = None


def warn_once(key: Hashable, emit: Callable[[], None]) -> None:

    with _keys_lock:
        seen = _PROCESS_WARNING_KEYS if _scope_keys is None else _scope_keys
        if key in seen:
            return
        seen.add(key)
    emit()


def _level_from_verbosity(verbosity: int) -> int:
    if verbosity <= 0:
        return std_logging.WARNING
    if verbosity == 1:
        return std_logging.INFO
    return std_logging.DEBUG


def configure_logging(json_mode: bool = False, verbosity: int = 0) -> None:

    level = _level_from_verbosity(verbosity)
    # Route log output to stderr so it never pollutes JSON/structured stdout.
    handler = std_logging.StreamHandler(sys.stderr)
    handler.setFormatter(std_logging.Formatter("%(message)s"))
    # force=True replaces handlers installed by libraries like FastMCP before configure_logging().
    std_logging.basicConfig(level=level, handlers=[handler], force=True)

    renderer: structlog.typing.Processor = (
        structlog.processors.JSONRenderer() if json_mode else structlog.dev.ConsoleRenderer()
    )

    structlog.configure(
        processors=[
            structlog.contextvars.merge_contextvars,
            structlog.processors.add_log_level,
            structlog.processors.TimeStamper(fmt="iso", utc=True),
            structlog.processors.StackInfoRenderer(),
            renderer,
        ],
        wrapper_class=structlog.make_filtering_bound_logger(level),
        # Route structlog output to stderr so it never pollutes JSON stdout.
        logger_factory=structlog.PrintLoggerFactory(file=sys.stderr),
        # Not cached: a module logger must follow a later configure (tests, nested main()).
        cache_logger_on_first_use=False,
    )
