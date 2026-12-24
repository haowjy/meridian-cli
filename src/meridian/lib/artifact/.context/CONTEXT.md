# Artifact serving

Tailscale port 443 does not route to local serve handlers on some nodes, and
well-known ports can clobber unrelated serves. Funnel uses public port 10000;
its local backend uses a separate high port. See KB
`research/tailscale-serve-semantics.md`.

Tailscale forwards the full path, so `_serve_dir.py` strips the slug in
`translate_path`; directory redirects retain the prefix.

## How a serve ends

The detached process behind a serve (`_serve_dir.py`) owns its deadline, so nothing has to run
later. When it passes, the process answers every request with 410, removes its route, drops its
record and exits.

- **It keeps the port until the route is gone.** `--bg` routes live in Tailscale's own state: they
  survive the server and a reboot, answering 502 while nothing listens. Any program that then binds
  the port is published at that URL, on the internet for a Funnel. If Tailscale is down at the
  deadline, the process holds the port, still answering 410, and retries.
- **The deadline is wall-clock time.** Python's sleeps and the monotonic clock stop while a Linux
  machine is suspended, so the process checks the clock every few seconds, and each request checks
  it too.
- **`Serve.expires_at` is the only expiry rule.** The process receives its whole `Serve` record as
  its argument and does not reread `serves.json`: a lost record must not leave it running forever.

A process that died can't clean up. `artifact serve` and `artifact gc` sweep what is left: serves
past their deadline (including those started by builds whose servers had none) and serves whose
process is gone, since nothing restarts one. `--persistent` serves are never swept.

`tailscale ... off` fails when the path is already gone, so teardown first looks the route up; a
missing one counts as removed, and one that now points at another port belongs to someone else.

Tailscale's foreground mode, which drops a route when its client dies, would also cover crashes,
but it allows one client per public port and every Funnel serve shares port 10000.
