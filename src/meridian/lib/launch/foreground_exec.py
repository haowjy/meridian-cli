"""Start one gated foreground command from a fresh interpreter, not a preexec_fn."""

import ctypes
import os
import signal
import sys

_PR_SET_PDEATHSIG = 1


def main() -> None:
    _, gate_fd, parent_pid, *command = sys.argv
    if sys.platform == "linux":
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.prctl(_PR_SET_PDEATHSIG, int(signal.SIGHUP), 0, 0, 0) != 0:
            errno = ctypes.get_errno()
            raise OSError(errno, os.strerror(errno))
        # prctl does not send a retroactive signal if the parent died before installation.
        if os.getppid() != int(parent_pid):
            raise SystemExit(128 + signal.SIGHUP)

    with os.fdopen(int(gate_fd), "rb", buffering=0) as gate:
        if gate.read(1) != b"1":
            raise SystemExit(125)

    # Python ignores SIGPIPE; the Popen restore_signals policy still applies to the TUI.
    for name in ("SIGPIPE", "SIGXFSZ", "SIGXFZ"):
        number = getattr(signal, name, None)
        if number is not None:
            signal.signal(number, signal.SIG_DFL)
    os.execvp(command[0], command)


if __name__ == "__main__":
    main()
