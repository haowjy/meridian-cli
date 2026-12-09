"""Write the sandboxed watcher script, form its command, and probe its read-only lock."""

from __future__ import annotations

import hashlib
import os
import shlex
import time
from contextlib import suppress
from pathlib import Path

from meridian.lib.harness.agy.state import (
    legacy_watch_lock_path,
    watch_lock_path,
    watch_root,
)
from meridian.lib.platform import fcntl
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text

POLL_SECONDS = 1.0
_STALE_SCRIPT_SECONDS = 24 * 60 * 60

# agy's sandbox hides both the installed CLI and the plugin directory, exposing only
# watch_root() (read-only, granted in user_settings.py) and system Perl. The hook writes
# the loop into watch_root() under a content-hashed name so the model's instruction stays
# short and an upgrade never rewrites a script an older or running watcher reads.
_WATCHER = r"""use strict;
use warnings;
use Fcntl qw(:flock);
use File::Basename qw(dirname);
use Time::HiRes qw(stat sleep);

my ($proc, $id) = @ARGV;
unless (defined($proc) && defined($id) && length($proc) && length($id)) {
    print "Meridian watcher requires process and conversation arguments.\n";
    exit;
}
my $poll = __POLL__;
my $root = dirname($0);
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


def _script_source(*, poll_seconds: float, report_polls: bool) -> str:
    # Instrument the observations without substituting a different decision loop.
    busy = (
        'if (-e $busy) { print "busy ", join(" ", map { signature($_) } @stamps), "\\n"; }'
        if report_polls
        else ""
    )
    idle = 'print "idle poll\\n" unless $has_message || $has_result;' if report_polls else ""
    return (
        _WATCHER.replace("__POLL__", repr(poll_seconds))
        .replace("# BUSY_POLL", busy)
        .replace("# IDLE_POLL", idle)
    )


def _ensure_script(*, poll_seconds: float, report_polls: bool) -> Path:
    source = _script_source(poll_seconds=poll_seconds, report_polls=report_polls)
    digest = hashlib.sha256(source.encode("utf-8")).hexdigest()[:12]
    root = watch_root()
    path = root / f"watcher-{digest}.pl"
    try:
        # Refresh mtime on reuse so an active build installed over a day ago is not pruned
        # when another build (e.g. a dev checkout) writes a different hash.
        os.utime(path, None)
    except FileNotFoundError:
        atomic_write_text(path, source, durable=False, permissions=PRIVATE_FILE_MODE)
        # Another installed build (a dev checkout beside the release) may have just handed
        # its model a script of its own, so only scripts a day old go; a running Perl has
        # already read its file.
        cutoff = time.time() - _STALE_SCRIPT_SECONDS
        for old in root.glob("watcher-*.pl"):
            with suppress(OSError):
                if old != path and old.stat().st_mtime < cutoff:
                    old.unlink()
    return path


def _command(process: str, conversation: str, *, report_polls: bool = False) -> list[str]:
    script = _ensure_script(poll_seconds=POLL_SECONDS, report_polls=report_polls)
    return ["/usr/bin/perl", script.as_posix(), process, conversation]


def start_instructions(process: str, conversation: str) -> str:
    return (
        f"Run `{shlex.join(_command(process, conversation))}` with run_command "
        "(IsDaemon true, WaitMsBeforeAsync 500), then end your turn without waiting for it."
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


__all__ = ["start_instructions", "watcher_running"]
