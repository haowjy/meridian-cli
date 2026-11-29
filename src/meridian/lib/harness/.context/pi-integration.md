# lib/harness/ — Pi Integration

Create and fork mint a fresh UUID4. Resume/fork source selection requires
one exact filename suffix and a matching session header, and passes an absolute
path to Pi. Missing/empty files cannot be resumed: Pi would silently create a new
identity there. Post-exit verification checks only the assigned entry (including
the fork parent); an unmaterialized create stays bound and pending. It never
selects a newest/cwd-matching journal. Meridian writes no Pi native journal; relocate
rewrites only its header `cwd` and links it into the moved project's folder.

A new session's store is Pi's own folder for the launch cwd (`resolve_pi_session_dir`),
so plain `pi -r` lists it. A resume keeps its recorded store, including the
`~/.meridian/meridian-pi/sessions/` folders older builds used, through
`_MERIDIAN_PI_SESSION_STORE`, not `PI_CODING_AGENT_SESSION_DIR`: a nested launch
inherits the env, and would read an inherited Pi variable as the user's own
setting and write its sessions flat into the parent's folder.
