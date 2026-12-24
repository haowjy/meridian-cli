# Artifact serving

Tailscale port 443 does not route to local serve handlers on some nodes, and
well-known ports can clobber unrelated serves. Funnel uses public port 10000;
its local backend uses a separate high port. See KB
`research/tailscale-serve-semantics.md`.

Tailscale forwards the full path, so `_serve_dir.py` strips the slug in
`translate_path`; directory redirects retain the prefix.

## One process owns a serve

The detached process behind a serve (`_serve_dir.py`) binds the port, records the serve, adds the
route, answers the launcher, and later takes all of it down. The launcher only starts it and reads
that one answer from its stdout. A launcher that set up the route for a server it had started could
publish a port some other program had taken, or die with the route half made.

- **Claim to route is one hold of the registry lock,** so nothing sweeps a half-made serve. If the
  launcher is already gone when the answer is written, the process takes the serve down again. A
  launcher killed after that write but before it reads leaves a serve nobody was told about; it is
  recorded, so `list` shows it and `stop` or its TTL ends it.
- **A `tailscale` command that changes routes inherits the lock's descriptor.** If its caller is
  killed, the command runs on and may still add the route. The lock stays held until it exits, so
  a sweep can't find the route absent and forget it too early. The 30-second limit on a command dies
  with its caller, so an orphan that hangs blocks every other `artifact` change until it exits;
  they fail after 90 seconds and remove nothing.
- **It keeps the port until the route is gone.** `--bg` routes live in Tailscale's own state: they
  survive the server and a reboot, answering 502 while nothing listens. Any program that then binds
  the port is published at that URL, on the internet for a Funnel. If Tailscale is down at the
  deadline, the process holds the port, answering 410, and retries.
- **It ends at its wall-clock deadline or after its elapsed lifetime, whichever is first,** and stays
  ended. The wall clock covers a virtual machine that was paused; the elapsed clock, which counts
  suspended time, covers a clock set back. Sleeps stop while Linux is suspended, so the process
  checks every few seconds, and each request checks too.
- It does not reread `serves.json`: a lost record must not leave it running forever.

A process that died can't clean up. `artifact serve` and `artifact gc` sweep what is left: serves
past `Serve.expires_at` (including those started by 0.43.8 and older, whose servers have no
deadline) and serves whose process is gone, since nothing restarts one. `--persistent` serves are
never swept.

A route belongs to a serve only if its path and full target match, and teardown leaves any other
target alone. A new serve can't match a route it didn't add: it never takes a port that some
Tailscale route already forwards to, and it refuses a path that is already published, which
Tailscale would replace silently. A status Meridian can't read is an error, never "no route".
`tailscale ... off` fails when the path is already gone, so teardown looks first.

Tailscale's foreground mode, which drops a route when its client dies, would also cover crashes,
but it allows one client per public port and every Funnel serve shares port 10000.
