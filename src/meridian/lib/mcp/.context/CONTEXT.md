# The `meridian` tool

The tool runs allowed Meridian commands outside the harness's sandbox, so this is a security
boundary. One process per agent stays for the whole session; it is Rust to keep that process
small: idle, about 1 MB on Linux and 1.7 MB on macOS, where Python took 53 to 72 MB.

| Step | Process | Does |
|---|---|---|
| Launch | `meridian harness-mcp stdio` (or `agy` in a spawn) | Works out the description, deadline and directories, then execs `meridian-mcp` with them as one JSON argument |
| Session | `meridian-mcp` | Speaks MCP; starts, cancels and reaps one child per call; caps output |
| Call | `meridian harness-mcp call 1 DEADLINE args -- WORDS...` | Admits or refuses the words, then becomes that command |

- **Only Python judges a command** (`tool.py`, from the CLI catalog), in the process that then
  runs it. Rust passes the words on unread. Never give it a list of commands.
- **The answer channel authorizes nothing.** The child's stdin is a socket on which it writes
  "admitted" or the refusal, and Rust only reads it to word the result. A child that can't
  write the answer stops: its helper is gone.
- **The words are real OS arguments after `--`.** The kernel applies its own limits to them, and an
  older Meridian started by a newer helper can't read them as its own options.
- **A helper outlives an upgrade** and calls whichever Python is installed then. `_CALL_VERSION`
  in `helper.py` names the arguments and the answer. With no answer (an older build), Rust
  says nothing ran and to restart the session. It never retries.
- **The environment is inherited and never written into the JSON argument**, which any local
  user can read.
- **Each call picks its directory**: the task directory is a link that moves.
- **Interactive agy is served from Python** (`server.py`), because that process holds the session's
  rows, locks and control socket. The same server is the fallback when `meridian-mcp` is missing
  or can't start, so the tool keeps working. Its result text and `format_result` in Rust must match.
