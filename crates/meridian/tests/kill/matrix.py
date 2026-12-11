"""Black-box crash-points build checks. See ../../.context/CONTEXT.md."""

import collections
import errno
import fcntl
import hashlib
import json
import os
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import uuid
from pathlib import Path

BIN = Path(os.getenv("MATRIX_BIN", "target/debug")).resolve()
REPLACEMENT = Path(os.getenv("MATRIX_REPLACEMENT_BIN", str(BIN.parent / "release"))).resolve()
LIVE = os.getenv("MATRIX_LIVE") == "1"
DISK = os.getenv("MATRIX_DISK")
LINUX = sys.platform.startswith("linux")


def until(probe, timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if value := probe():
            return value
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {probe.__name__}")


def script(path, body):
    path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
    path.chmod(0o700)


def result(proc, timeout=30):
    out, err = proc.communicate(timeout=timeout)
    assert proc.returncode == 0, (proc.args, proc.returncode, err)
    return json.loads(out)


def alive(pid):
    state = subprocess.run(
        ["ps", "-p", str(pid), "-o", "stat="], capture_output=True
    ).stdout.strip()
    return bool(state and not state.startswith(b"Z"))


def cleanup_pid(pid):
    try:
        if alive(pid):
            os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def live_caller():
    env = os.environ
    if "MERIDIAN_NEXT_TOKEN" in env:
        raise PermissionError("cannot transfer a Rust thread token to an isolated daemon")
    keys = (
        "_MERIDIAN_CALLER_BOUNDARY",
        "_MERIDIAN_DEPTH",
        "_MERIDIAN_CALLER_MAX_DEPTH",
        "MERIDIAN_SPAWN_ID",
        "MERIDIAN_CHAT_ID",
        "MERIDIAN_TASK_DIR",
        "MERIDIAN_PROJECT_DIR",
    )
    caller = {k: env[k] for k in keys if k in env}
    if "_MERIDIAN_CALLER_BOUNDARY" in caller:
        if json.loads(caller["_MERIDIAN_CALLER_BOUNDARY"]).get("spawn") is not True:
            raise PermissionError("live Claude requires caller spawn permission")
        if not (caller.get("MERIDIAN_SPAWN_ID") or caller.get("MERIDIAN_CHAT_ID")):
            raise PermissionError("live Claude requires a stable managed caller identity")
        caller.setdefault("MERIDIAN_PROJECT_DIR", str(Path.cwd()))
    elif "MERIDIAN_SPAWN_ID" in caller or "MERIDIAN_CHAT_ID" in caller:
        raise PermissionError("managed caller missing boundary")
    return caller


class Matrix(unittest.TestCase):
    def setUp(self):
        self.caller = live_caller() if self._testMethodName.startswith("test_live_") else {}
        workspace = self.caller.get("MERIDIAN_TASK_DIR") or self.caller.get("MERIDIAN_PROJECT_DIR")
        temp = tempfile.TemporaryDirectory(prefix="rust-step1-matrix-", dir=workspace)
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.home = self.root / "home"
        self.err = self.root / "diagnostics"
        self.cli = self.root / "meridian-next"
        self.holder = self.root / "meridian-hold-v1"
        self.delayed_holder = self.root / "delayed-meridian-hold"
        self.binaries = ((self.cli, "meridian-next"), (self.holder, "meridian-hold"))
        for exe, name in self.binaries:
            shutil.copy2(BIN / name, exe)
        self.mars = self.root / "mars"
        bundle = dict(
            version=4,
            agent_body="Answer briefly.",
            routing=dict(harness="claude", harness_model="haiku"),
            skills=dict(loaded=[]),
            tools=dict(rules=[]),
        )
        script(self.mars, "echo " + shlex.quote(json.dumps(bundle)))
        self.env = dict(
            PATH=os.defpath,
            MERIDIAN_NEXT_TEST_CLAUDE=str(BIN / "fake-claude"),
            MERIDIAN_NEXT_TEST_MARS=str(self.mars),
            MERIDIAN_NEXT_TEST_CACHE_SECS="0",
            FAKE_CLAUDE_READS=str(self.root / "reads"),
        )
        self.gate = self.root / "gate"
        self.daemon = None
        self.clients = []
        self.volumes = []
        self.addCleanup(self.cleanup_volumes)
        self.addCleanup(self.cleanup_run)

    def cleanup_volumes(self):
        for volume in self.volumes:
            volume.cleanup()

    @staticmethod
    def socket_for(path):
        digest = hashlib.sha256(os.fsencode(path)).hexdigest()[:32]
        return Path(f"/tmp/meridian-next-{os.getuid()}/{digest}.sock")

    @property
    def sock(self):
        return self.socket_for(self.home / "run/daemon")

    def cleanup_run(self):
        self.gate.unlink(missing_ok=True)
        (self.root / "start-gate").unlink(missing_ok=True)
        for proc in self.clients:
            if proc.poll() is None:
                proc.kill()
            proc.communicate()
        # Retire even a daemon detached by a retrying CLI.
        self.cli.unlink(missing_ok=True)
        if self.daemon and self.daemon.poll() is None:
            try:
                self.daemon.wait(3)
            except subprocess.TimeoutExpired:
                self.daemon.kill()
                self.daemon.wait()
        # A detached successor can drain after closing its listener.
        lock = self.home / "run/daemon.lock"
        if lock.exists():
            with lock.open("rb") as fd:

                def daemon_stopped():
                    try:
                        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except BlockingIOError:
                        return False
                    return True

                until(daemon_stopped, 5)
        self.sock.unlink(missing_ok=True)

        # The per-case executable path identifies even a holder that never logged start.
        rows = subprocess.check_output(["ps", "-axww", "-o", "pid=,ppid=,command="], text=True)
        processes = [line.split(None, 2) for line in rows.splitlines()]
        holder_argv = (f"{self.holder} ", f"/bin/sh {self.holder} ", f"{self.delayed_holder} ")
        holders = {int(pid) for pid, _, argv in processes if argv.startswith(holder_argv)}
        for pid, parent, _ in processes:
            if int(parent) in holders and int(pid) not in holders:
                cleanup_pid(int(pid))
        for pid in holders:
            cleanup_pid(pid)
        for log in self.home.glob("state/projects/*/threads/*/runs/*.log"):
            self.socket_for(log).unlink(missing_ok=True)

    def start(self, point="", delay=0):
        env = dict(
            self.env, MERIDIAN_NEXT_CRASH_POINT=point, MERIDIAN_NEXT_TEST_HOLDER_DELAY_MS=str(delay)
        )
        with self.err.open("ab") as err:
            self.daemon = subprocess.Popen(
                [self.cli, "daemon", "--home", self.home], env=env, cwd=self.root, stderr=err
            )
        until(lambda: self.sock.exists())

    def command(self, *args, token=None):
        env = dict(self.env, **self.caller, MERIDIAN_NEXT_HOME=str(self.home))
        if token is not None:
            env["MERIDIAN_NEXT_TOKEN"] = token
        proc = subprocess.Popen(
            [self.cli, "spawn", *args, "--json"],
            cwd=self.root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.clients.append(proc)
        return proc

    def spawn(self, prompt):
        self.assertEqual(result(self.command("-a", "proof", "-p", prompt))["handle"], "p1")
        (self.journal,) = self.home.glob("state/projects/*/threads/p1/journal.jsonl")
        self.log = self.journal.parent / "runs/1.log"

    def records(self, kind):
        rows = []
        if not self.log.exists():
            return rows
        for line in self.log.read_bytes().split(b"\n"):
            if line.endswith(b"\t!"):
                head, body = line[:-2].split(b"\t", 1)
                if head.split()[1].decode() == kind:
                    rows.append(body)
        return rows

    def messages(self, turns, answers=0, fake=True):
        logged = [json.loads(row) for row in self.records("in")]

        def ids(rows):
            return [
                (
                    row["type"],
                    row.get("uuid") if row["type"] == "user" else row["response"]["request_id"],
                )
                for row in rows
            ]

        received = ids(logged)
        self.assertEqual(len(received), len(set(received)), received)
        self.assertEqual(
            collections.Counter(kind for kind, _ in received),
            collections.Counter(user=turns, control_response=answers),
        )
        if fake:
            path = self.root / "reads"
            reads = (
                [json.loads(line) for line in path.read_bytes().splitlines()]
                if path.exists()
                else []
            )
            self.assertEqual(ids(reads), received)
        else:
            queued = [
                r["command_uuid"]
                for raw in self.records("out")
                if (r := json.loads(raw)).get("type") == "command_lifecycle"
                and r.get("state") == "queued"
            ]
            self.assertEqual(queued, [value for kind, value in received if kind == "user"])
        if turns:
            birth = json.loads(self.journal.read_text().splitlines()[0])
            self.assertIn(("user", birth["prompt_id"]), received)

    def wait(self):
        return self.command("wait", "p1", "--timeout", "60")

    def show(self, handle="p1"):
        return result(self.command("show", handle))

    def finished(self, waiter, status="ok", live=False):
        (row,) = result(waiter, 75)["threads"]
        show = until(lambda: s if (s := self.show())["process"] == "dormant" else None)
        self.assertEqual(row["status"], show["status"], show)
        self.assertEqual(show["status"], status, show)
        if status == "ok":
            report = Path(show["report_path"]).read_text()
            self.assertEqual(report, row["report"])
            self.assertEqual(report.strip().lower().rstrip(".!") if live else report, "pineapple")
        else:
            self.assertIsNone(show["report_path"])
        return show

    def block(self, phase):
        self.env["FAKE_CLAUDE_GATE"] = phase
        self.gate.touch()

    def wire(self, op, **fields):
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(5)
            sock.connect(str(self.sock))
            with sock.makefile("rwb", buffering=0) as wire:
                wire.write(b'{"build":"matrix","versions":[1]}\n')
                json.loads(wire.readline())
                wire.write(json.dumps(dict(id=1, op=op, input=fields)).encode() + b"\n")
                return json.loads(wire.readline())

    def turn(self, point, prompt="slow", live=False):
        ask = prompt == "ask"
        if point.startswith("after_answer_"):
            self.block("tool_result")
        self.start(point, delay=500)
        self.spawn(prompt)
        waiter = self.wait()
        self.assertIsNone(self.daemon.poll())
        self.assertEqual(self.daemon.wait(60), -signal.SIGABRT, self.err.read_text())
        if point == "after_answer_written":
            show = self.show()
            (ask_id,) = show["open_asks"]
            (answer,) = [i for i in show["intents"] if i["ask"] == ask_id]
            self.assertEqual(answer["state"], "sent")
            self.assertIsNone(waiter.poll())
        if point == "after_answer_journaled":
            show = self.show()
            (ask_id,) = show["open_asks"]
            (lost,) = [
                i for i in show["intents"] if i["ask"] == ask_id and i["state"] == "not_sent"
            ]
            self.assertEqual(lost["state"], "not_sent")
            # The lost intent must not reserve the ask. The successor issues a new deny.
            until(lambda: len(self.records("in")) == 2)
            self.assertIsNone(waiter.poll())
        self.gate.unlink(missing_ok=True)
        before = point == "after_intent_journaled"
        show = self.finished(waiter, "failed" if before else "ok", live)
        self.messages(int(not before), int(ask), fake=not live)
        states = ["not_sent"] if before else ["accepted"] * (1 + ask)
        if point == "after_answer_journaled":
            states.append("not_sent")
        self.assertCountEqual([i["state"] for i in show["intents"]], states)

    def test_before_send(self):
        self.turn("after_intent_journaled")

    def test_holder_accepted(self):
        self.turn("after_sent")

    def test_queued(self):
        self.turn("after_accepted")

    def test_mid_turn(self):
        marker = str(uuid.uuid4())
        self.env["MATRIX_CLIENT_MARKER"] = marker
        wrapper = self.root / "check-env"
        script(
            wrapper,
            """
test -n "$MATRIX_CLIENT_MARKER" && test -n "$MERIDIAN_NEXT_TOKEN"
test -z "${MERIDIAN_NEXT_CRASH_POINT+x}" && test -z "${MERIDIAN_NEXT_TEST_MARS+x}"
exec """
            + shlex.quote(str(BIN / "fake-claude"))
            + ' "$@"',
        )
        self.env["MERIDIAN_NEXT_TEST_CLAUDE"] = str(wrapper)
        self.turn("mid_turn")
        for path in (self.home / "state").rglob("*"):
            if path.is_file():
                self.assertNotIn(marker.encode(), path.read_bytes())

    def test_answer_written(self):
        self.turn("after_answer_written", "ask")

    def test_answer_journaled(self):
        self.turn("after_answer_journaled", "ask")

    def holder_pids(self):
        (start,) = until(lambda: self.records("start"))
        holder, _, harness, _, _ = start.split()
        return int(holder), int(harness)

    def holder_death(self, live=False):
        if not live:
            self.block("queued")
        self.start()
        self.spawn("Reply with the word pineapple" if live else "slow")
        if live:
            until(
                lambda: any(json.loads(r).get("state") == "queued" for r in self.records("out")), 60
            )
        else:
            until(lambda: (self.root / "reads").exists())
        holder, harness = self.holder_pids()
        rss = self.memory(holder) if live else None
        os.kill(holder, signal.SIGKILL)
        show = self.finished(self.wait(), "failed")
        self.assertEqual(show["intents"][0]["state"], "accepted" if live else "unknown")
        self.assertEqual(show["exit"]["incomplete_cleanup"], not LINUX)
        if LINUX:
            until(lambda: not alive(harness))
        self.messages(1, fake=not live)
        self.gate.unlink(missing_ok=True)
        if rss is not None:
            self.assertLess(rss * 1024, 10_000_000, "combined Meridian RSS")

    def test_holder_death(self):
        self.holder_death()

    def delayed_start(self, cancel):
        gate = self.root / "start-gate"
        gate.touch()
        script(
            self.holder,
            "while [ -e start-gate ]; do sleep .02; done\nexec "
            + shlex.quote(str(self.delayed_holder))
            + ' "$@"',
        )
        shutil.copy2(BIN / "meridian-hold", self.delayed_holder)
        self.start()
        self.spawn("slow")
        until(self.log.exists)
        self.assertEqual(self.log.stat().st_size, 0)
        if cancel:
            self.assertIn("ok", self.wire("spawn.cancel", key=str(uuid.uuid4()), handle="p1"))
        self.daemon.kill()
        self.daemon.wait()
        waiter = self.wait()
        with self.log.open() as log, self.assertRaises(BlockingIOError):
            fcntl.flock(log, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.assertNotIn("process.ended", self.journal.read_text())
        self.assertIsNone(waiter.poll())
        gate.unlink()
        show = self.finished(waiter, "cancelled" if cancel else "failed")
        self.assertIsNone(show["exit"]["reason"])
        self.assertEqual(show["intents"][0]["state"], "not_sent")
        self.messages(0)

    def test_delayed_start(self):
        self.delayed_start(False)

    def test_cancel_during_start(self):
        self.delayed_start(True)

    def exit_while_down(self, success):
        self.block("result")
        self.start("mid_turn")
        self.spawn("exit_after_result" if success else "exit_mid_turn")
        self.assertEqual(self.daemon.wait(10), -signal.SIGABRT)
        self.gate.unlink()
        code = 0 if success else 23
        until(lambda: self.records("exit"))
        self.assertTrue(self.records("exit")[0].startswith(f"code {code} group ".encode()))
        show = self.finished(self.wait(), "ok" if success else "failed")
        self.assertEqual(show["exit"]["code"], code)
        self.assertEqual(show["intents"][0]["state"], "accepted")
        self.messages(1)

    def test_failed_exit_while_down(self):
        self.exit_while_down(False)

    def test_successful_exit_while_down(self):
        self.exit_while_down(True)

    def test_image_replacement(self):
        self.block("result")
        self.start()
        self.spawn("slow")
        until(lambda: self.show()["intents"] and self.show()["intents"][0]["state"] == "accepted")
        original = self.holder_pids()
        self.replace_binaries()
        self.assertEqual(self.daemon.wait(5), 0)
        self.assertTrue(all(map(alive, original)))
        self.assertEqual(self.show()["process"], "open")
        self.gate.unlink()
        self.finished(self.wait())
        self.assertEqual(self.holder_pids(), original)
        self.messages(1)

    def replace_binaries(self):
        for exe, name in self.binaries:
            replacement = self.root / "replacement"
            other = REPLACEMENT / name
            self.assertNotEqual(
                other.read_bytes(), exe.read_bytes(), "build a different replacement"
            )
            shutil.copy2(other, replacement)
            replacement.replace(exe)

    def test_replace_while_sent(self):
        self.env["FAKE_CLAUDE_MODE"] = "ignore_stdin"
        self.start()
        self.spawn("silent")
        until(lambda: self.show()["intents"] and self.show()["intents"][0]["state"] == "sent")
        original = self.holder_pids()
        self.replace_binaries()
        self.assertEqual(self.daemon.wait(5), 0)
        self.assertTrue(all(map(alive, original)))
        show = self.show()
        self.assertEqual(show["intents"][0]["state"], "sent")
        self.assertEqual(show["process"], "open")
        self.assertEqual(self.holder_pids(), original)
        self.assertEqual(len(self.records("in")), 1)
        self.assertFalse((self.root / "reads").exists())
        self.assertIn("ok", self.wire("spawn.cancel", key=str(uuid.uuid4()), handle="p1"))
        show = self.finished(self.wait(), "cancelled")
        self.assertEqual(show["intents"][0]["state"], "unknown")
        self.assertEqual(sum(json.loads(row)["type"] == "user" for row in self.records("in")), 1)

    def test_cancel_cascade_after_crash(self):
        self.env["MERIDIAN_NEXT_TEST_CACHE_SECS"] = "60"
        wrapper = self.root / "capture-token"
        script(
            wrapper,
            'test -e parent-token || printf %s "$MERIDIAN_NEXT_TOKEN" > parent-token\nexec '
            + shlex.quote(str(BIN / "fake-claude"))
            + ' "$@"',
        )
        self.env["MERIDIAN_NEXT_TEST_CLAUDE"] = str(wrapper)
        self.start("after_cancel_root")
        self.spawn("success")
        self.assertEqual(result(self.wait())["threads"][0]["status"], "ok")
        token = (self.root / "parent-token").read_text()
        child = result(self.command("-a", "proof", "-p", "success", token=token))["handle"]
        self.assertEqual(result(self.command("wait", child))["threads"][0]["status"], "ok")
        self.assertEqual(self.show(child)["process"], "open")
        with self.assertRaises(json.JSONDecodeError):
            self.wire("spawn.cancel", key=str(uuid.uuid4()), handle="p1")
        self.assertEqual(self.daemon.wait(10), -signal.SIGABRT)
        for handle in ("p1", child):
            show = until(
                lambda handle=handle: (
                    s if (s := self.show(handle))["process"] == "dormant" else None
                )
            )
            self.assertEqual(show["status"], "ok")
            self.assertEqual(Path(show["report_path"]).read_text(), "pineapple")

    def test_group_survives_holder_loss(self):
        wrapper = self.root / "group-worker"
        script(
            wrapper,
            'sleep 30 &\necho "$!" > worker-pid\nexec '
            + shlex.quote(str(BIN / "fake-claude"))
            + ' "$@"',
        )
        self.env["MERIDIAN_NEXT_TEST_CLAUDE"] = str(wrapper)
        self.block("queued")
        self.start()
        self.spawn("slow")
        until(lambda: (self.root / "reads").exists())
        worker = int((self.root / "worker-pid").read_text())
        self.addCleanup(cleanup_pid, worker)
        holder, harness = self.holder_pids()
        self.assertEqual(os.getpgid(worker), harness)
        os.kill(holder, signal.SIGKILL)
        show = self.finished(self.wait(), "failed")
        self.assertTrue(show["exit"]["incomplete_cleanup"])
        self.assertTrue(alive(worker))
        self.assertEqual(alive(harness), not LINUX)
        self.messages(1)

    def test_late_answer_on_replay(self):
        self.block("withdraw_ask")
        self.start("after_answer_journaled")
        self.spawn("late_answer")
        self.assertEqual(self.daemon.wait(10), -signal.SIGABRT)
        self.gate.unlink()
        event = until(
            lambda: next(
                (
                    r
                    for raw in self.records("out")
                    if (r := json.loads(raw))["type"] == "control_cancel_request"
                ),
                None,
            )
        )
        answer = json.dumps(
            dict(
                type="control_response",
                response=dict(
                    subtype="success",
                    request_id=event["request_id"],
                    response=dict(behavior="deny", message="late"),
                ),
            )
        ).encode()
        # A fenced writer supplies the exact complete input the old writer could have logged.
        socket_path = self.socket_for(self.log)

        def log_answer():
            with socket.socket(socket.AF_UNIX) as peer:
                peer.settimeout(5)
                peer.connect(str(socket_path))
                with peer.makefile("rb") as stream:
                    if not stream.readline().startswith((b"OK 1 ", b"OK 2 ")):
                        return False
                    frame = b"I" + answer
                    peer.sendall(len(frame).to_bytes(4, "big") + frame)
                    return True

        until(log_answer)
        until(lambda: len(self.records("in")) == 2)
        show = self.finished(self.wait())
        self.messages(1, 1)
        (state,) = [i["state"] for i in show["intents"] if i["ask"]]
        self.assertEqual(state, "unknown")

    def private_disk(self):
        disk = Path(DISK).resolve()
        self.assertTrue(disk.is_mount())
        self.assertLessEqual(shutil.disk_usage(disk).total, 32 * 1024**2)
        temp = tempfile.TemporaryDirectory(dir=disk)
        self.volumes.append(temp)
        return Path(temp.name)

    def fill(self, disk):
        filler = disk / "fill"
        with filler.open("xb", buffering=0) as stream:
            for n in (65536, 4096, 512):
                try:
                    while stream.write(b"x" * n):
                        pass
                except OSError as err:
                    self.assertEqual(err.errno, errno.ENOSPC)
        self.addCleanup(filler.unlink, missing_ok=True)
        return filler

    @unittest.skipUnless(DISK, "requires private bounded filesystem")
    def test_log_enospc(self):
        disk = self.private_disk()
        self.home = disk / "home"
        self.block("queued")
        self.start("after_sent")
        self.spawn("burst")
        self.assertEqual(self.daemon.wait(10), -signal.SIGABRT)
        filler = self.fill(disk)
        self.gate.unlink()
        until(lambda: (self.root / "burst-started").exists())
        time.sleep(0.4)
        self.assertFalse((self.root / "burst-finished").exists())
        self.assertLess(self.log.stat().st_size, 2 * 1024**2)
        filler.unlink()
        self.finished(self.wait())
        seq = [
            r["seq"]
            for line in self.records("out")
            if (r := json.loads(line))["type"] == "matrix_burst"
        ]
        self.assertEqual(seq, list(range(2048)))
        self.messages(1)

    @unittest.skipUnless(DISK, "requires private bounded filesystem")
    def test_journal_enospc(self):
        disk = self.private_disk()
        self.block("queued")
        self.start()
        self.spawn("slow")
        until(lambda: self.show()["intents"] and self.show()["intents"][0]["state"] == "sent")
        # Only the journal is on the bounded volume. Give the next record room
        # for a prefix in the final block, then require another block.
        data = self.journal.read_bytes()
        dest = disk / "journal"
        block = os.statvfs(disk).f_bsize
        dest.write_bytes(data[:-1] + b" " * ((-len(data) - 8) % block) + b"\n")
        link = self.journal.with_suffix(".link")
        link.symlink_to(dest)
        link.replace(self.journal)
        filler = self.fill(disk)
        self.gate.unlink()
        self.assertNotEqual(self.daemon.wait(10), 0)
        self.assertIn("No space left", self.err.read_text())
        filler.unlink()
        self.finished(self.wait())
        for row in self.journal.read_bytes().splitlines():
            json.loads(row)
        self.messages(1)

    def live_env(self):
        real = shutil.which("claude")
        self.assertTrue(real)
        wrapper = self.root / "claude"
        # The real harness should have neither inherited session identity nor the test token.
        script(
            wrapper,
            "unset MERIDIAN_NEXT_HOME MERIDIAN_NEXT_TOKEN\nexec " + shlex.quote(real) + ' "$@"',
        )
        self.env.update(
            HOME=str(Path.home()), PATH=os.environ["PATH"], MERIDIAN_NEXT_TEST_CLAUDE=str(wrapper)
        )

    def memory(self, holder):
        rows = []
        for pid in [self.daemon.pid, holder]:
            rss = int(subprocess.check_output(["ps", "-p", str(pid), "-o", "rss="]))
            pss = None
            if LINUX:
                for row in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
                    if row.startswith("Pss:"):
                        pss = int(row.split()[1])
            rows.append((rss, pss))
        print(f"memory KiB (RSS, PSS): daemon={rows[0]} holder={rows[1]}", flush=True)
        return sum(rss for rss, _ in rows)

    @unittest.skipUnless(LIVE, "uses paid Claude")
    def test_live_queued(self):
        self.live_env()
        self.turn("after_accepted", "Reply with the word pineapple", live=True)

    @unittest.skipUnless(LIVE, "uses paid Claude")
    def test_live_mid_turn(self):
        self.live_env()
        self.turn("mid_turn", "Reply with the word pineapple", live=True)

    @unittest.skipUnless(LIVE, "uses paid Claude")
    def test_live_holder_death(self):
        self.live_env()
        self.holder_death(live=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
