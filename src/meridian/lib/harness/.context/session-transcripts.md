# lib/harness/ — Session Transcripts

`transcript.py` is the cross-harness read path for session data. It is independent of
the spawn/write paths and reads native JSONL or OpenCode SQLite/legacy JSON
storage. Runner `history.jsonl` is rejected as "not a native transcript", including
explicit `--file` reads. There is no runner-history decoder or fallback.

A shared `TranscriptValidation` (`transcript_frame.py`) tracks whether a stream reached
complete EOF or paused on a caller budget, separately from `rendering_reason`. Each
adapter supplies the event parser `session log` uses (`transcript_parser`); the default
is the shape-based shared parser. The parser's `display` makes message text readable for
`session log` and `export` (Claude's tag markup, `claude_transcript.py`); `--raw`, JSON
output and the search index keep the stored text.

Pi native `message` and RPC `message_end` share message extraction. Native
compactions create segments with recorded summaries; branch summaries and parent
changes are typed annotations in append order, not reconstructed active context.
Unknown material records/content set `rendering_reason`; consumers must not call
that a complete empty rendering. Raw storage remains unchanged.

`ops/session_transcript.py` and `ops/session_search_index.py` reach these readers only
through the adapter: a `native_db` source (a store shared by many sessions) opens with
`open_session_snapshot`, search checks a shared store's freshness with one
`session_witnesses` call (`native_store_shared`), and `reopen_projector` gives the view a
harness reopens its transcript with (Pi's persisted branch). A file passed by path
(`session log <file>`) is recognised by `session_detection.detect_transcript_file`, which
asks each reader's `transcript_file_facts` (header, own store, session ID in the name, or
a refusal such as OpenCode's database). The store that holds the file names its harness; a
copy outside any store takes the harness whose header predicate matched, so those
predicates must stay disjoint. `native_witness.Witness` is the shared freshness type.
OpenCode session existence and the complete row read share one read-only transaction. A V2
assistant message keeps its parts inline in `content` (older OpenCode) or as
`session_part` rows with `content` empty (newer); the reader attaches each message's rows,
in `ordinal` order, to its event as `parts`. Missing sources and database errors must not
become empty iteration; a present DB session wins over legacy JSON even when empty.

Only the shared normalizer translates these records. It preserves initial-user
setup and summary compactions; unsupported roles, parts and malformed material retain an
explicit rendering reason.

`agy` reads through the same ports: its `NativeStoreReader` supplies `transcript_parser`
and the file path.
