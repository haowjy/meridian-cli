"""Form the sandboxed watcher command and probe its shared read-only lock."""

from __future__ import annotations

import os
import shlex
from pathlib import Path

from meridian.lib.harness.agy.state import (
    is_safe_id,
    legacy_watch_lock_path,
    named_process_dir,
    watch_lock_path,
    watch_root,
)
from meridian.lib.platform import fcntl

POLL_SECONDS = 1.0
_DONT_RETRY = "Tell the user once, and don't start the watcher again this turn."

# agy's sandbox hides both the installed CLI and the plugin directory. The command
# carries the loop itself; system Perl supplies flock and subsecond stat on Linux and
# macOS. Paths are relative to the one read-only subtree granted in user_settings.py.
_WATCHER = r"""
my ($root, $proc, $id, $poll) = @ARGV;
my $parent = getppid();
my ($busy, $inbox, $child) = ("$proc/busy/$id", "stamps/$id", "$proc/children/$id");
$| = 1;
sub signature {
    my ($path, $cutoff) = @_;
    my @s = stat($path);
    return "" unless @s && (!defined($cutoff) || $s[9] <= $cutoff);
    return sprintf("%s:%.9f", $s[1], $s[9]);
}
unless (chdir($root)) {
    print "Meridian cannot see its watch directory. "
        . "Restart agy after Meridian adds its read permission.\n";
    exit;
}
my $lock;
unless (open($lock, "<", "$proc/$id.lock")) {
    print "Meridian has not set up the lock for this conversation. Do not retry this turn.\n";
    exit;
}
my $locked;
for (0..5) {
    last if $locked = flock($lock, LOCK_EX | LOCK_NB);
    sleep(0.05) if $_ < 5;
}
unless ($locked) {
    print "A watcher for this conversation already runs; there is nothing to start.\n";
    exit;
}
my $started = (stat($busy))[9];
my @stamps = ($inbox, $child);
my @offered = map { defined($started) ? signature($_, $started) : "" } @stamps;
print "Meridian watcher started.\n";
while (1) {
    sleep($poll);
    exit if getppid() != $parent;
    # BUSY_POLL
    next if -e $busy;
    my ($message, $result) = map { signature($_) } @stamps;
    my $has_message = $message ne "" && $message ne $offered[0];
    my $has_result = $result ne "" && $result ne $offered[1];
    # IDLE_POLL
    next unless $has_message || $has_result;
    print "A Meridian message arrived for this session.\n" if $has_message;
    print "A Meridian child result was ready for this session.\n" if $has_result;
    exit;
}
"""


def _command(process: str, conversation: str, *, report_polls: bool = False) -> list[str]:
    # Instrument the observations without substituting a different decision loop.
    busy = (
        'if (-e $busy) { print "busy ", join(" ", map { signature($_) } @stamps), "\\n"; }'
        if report_polls
        else ""
    )
    idle = 'print "idle poll\\n" unless $has_message || $has_result;' if report_polls else ""
    watcher = _WATCHER.replace("# BUSY_POLL", busy).replace("# IDLE_POLL", idle)
    return [
        "/usr/bin/perl",
        "-MFcntl=:flock",
        "-MTime::HiRes=stat,sleep",
        "-e",
        " ".join(line.strip() for line in watcher.splitlines() if line.strip()),
        "--",
        str(watch_root()),
        process,
        conversation,
        str(POLL_SECONDS),
    ]


def start_instructions(process: str, conversation: str) -> str:
    return (
        f"Run `{shlex.join(_command(process, conversation))}` exactly as given with run_command, "
        "WaitMsBeforeAsync 500 and IsDaemon true, so it runs in the background without keeping "
        "the turn active. "
        "Then end your turn without waiting for it or polling it."
    )


def cannot_watch(reason: str) -> str:
    return (
        f"This Meridian watcher cannot watch, so Meridian messages will wait until the user "
        f"types: {reason} {_DONT_RETRY}"
    )


def _try_lock(fd: int) -> bool:
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


def _held(path: Path, *, create: bool = False) -> bool:
    flags = os.O_RDONLY | os.O_CLOEXEC
    try:
        fd = os.open(path, flags | os.O_CREAT if create else flags, 0o600)
    except FileNotFoundError:
        if create:
            raise
        return False
    try:
        return not _try_lock(fd)
    finally:
        os.close(fd)  # closing releases a lock taken by the test


def watcher_running(proc_dir: Path, conversation: str, *, create: bool = True) -> bool:
    """Whether a process holds the conversation's watch lock (for the ``Stop`` hook).

    At Stop, creates the lock file, which the sandboxed watcher cannot. A watcher started
    before the watch subtree holds the old lock, which counts while it exists.
    """

    path = watch_lock_path(proc_dir, conversation)
    if create:
        path.parent.mkdir(parents=True, exist_ok=True)
    return _held(path, create=create) or _held(legacy_watch_lock_path(proc_dir, conversation))


def run(process: str, conversation: str) -> int:
    """Serve a watcher command an earlier hook already gave to the model."""

    if not is_safe_id(conversation):
        return 0
    if named_process_dir(process) is None:
        print(cannot_watch("The process name is not valid. Use the exact command the hook gives."))
        return 0
    argv = _command(process, conversation)
    os.execv(argv[0], argv)


__all__ = ["cannot_watch", "run", "start_instructions", "watcher_running"]
