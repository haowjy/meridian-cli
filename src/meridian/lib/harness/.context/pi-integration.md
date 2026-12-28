# lib/harness/ — Pi Integration

Create and fork mint a fresh UUID4. Resume/fork source selection requires
one exact filename suffix and a matching session header, and passes an absolute
path to Pi. Missing/empty files cannot be resumed: Pi would silently create a new
identity there. Post-exit verification checks only the assigned entry (including
the fork parent); an unmaterialized create stays bound and pending. It never
selects a newest/cwd-matching journal. Meridian writes no Pi native journal; relocate
rewrites only its header `cwd` and links it into the moved project's folder.

Relocate converges on rerun because the chat's old directory comes from the store, not
the header: in a store Pi keys by cwd, the recorded directory (launch cwd or control
root) whose folder name is the store's is where the chat was. Apply makes the link
first and rewrites the header last: once Meridian's own paths have moved (they move
even when Pi's part is refused), the header is the only record of the old place, so a
rerun with `--from`/`--to` still finds the chat until the header changes.

A new session's store is Pi's own folder for the launch cwd (`resolve_pi_session_dir`),
so plain `pi -r` lists it. A resume keeps its recorded store, including the
`~/.meridian/meridian-pi/sessions/` folders older builds used, through
`_MERIDIAN_PI_SESSION_STORE`, not `PI_CODING_AGENT_SESSION_DIR`: a nested launch
inherits the env, and would read an inherited Pi variable as the user's own
setting and write its sessions flat into the parent's folder.

An agent's prompt replaces Pi's own (`--system-prompt`), so an agent isn't also told it is a
coding assistant; a launch without an agent adds to it (`--append-system-prompt`). Each flag
makes Pi leave something out, and one extension per case puts it back:

- With `--append-system-prompt` Pi doesn't look for `APPEND_SYSTEM.md`, so
  `user-append-prompt` repeats Pi's lookup and puts the text ahead of Meridian's in the same
  section. It is not a second flag resolved in Python: whether a project's file applies depends
  on project trust, which Pi settles after it starts (an extension or the user's answer can
  decide), and passing an untrusted project's file would bypass it.
- With `--system-prompt` Pi finds `APPEND_SYSTEM.md` itself, so `user-append-prompt` must not
  load: the text would appear twice. Pi drops its `tools`, `rules` and `docs` sections.
  `tool-rules` restores the `promptGuidelines` of tools from extensions, whose descriptions may
  not repeat them. The built-in tools' own rules stay out: what a call needs is in their
  descriptions, and the rest is advice for Pi's coding assistant.

The user's `SYSTEM.md` loses to an agent, as `model_instructions_file` does on Codex.

Pi stores the prompt in the session as named sections and diffs them on each run. A chat an
older build started with the appended prompt therefore changes once, on its next launch. A
model whose Pi entry has `supportsMidConvoSystemMessages` gets the difference as a later system
message (cache kept, Pi's prompt still at the head); any other gets a rewritten head and one
uncached read. Remembering the old flag per chat would be state kept only for that.
