//! What `check-layers` holds the Rust crates to.

type Named<T> = &'static [(&'static str, T)];
type Names = &'static [&'static str];

#[derive(Clone, Copy)]
pub struct Rules {
    /// Crates that must never be among a crate's dependencies, of any kind and on any system.
    pub forbidden_dependencies: Named<Names>,
    /// Files that decide and do no I/O, and what they may therefore not name.
    pub pure_files: Names,
    pub impure_paths: Names,
    pub harnesses: Harnesses,
    pub platform: Platform,
    /// Each crate's layers, highest first, with their modules. A module may import its own layer and
    /// the ones below it. `lib` and `main` stand for what `lib.rs` and `main.rs` hold themselves.
    pub layers: Named<Named<Names>>,
    /// Imports of a higher layer that are there today, by crate, edge and file. Only ever remove one.
    pub allowed_upward_imports: Named<Named<Names>>,
    /// Modules that are in an import cycle today, all by the imports above. Only ever remove one.
    pub allowed_cycle_members: Named<Names>,
}

/// Only these may name a CLI's module, so that a new CLI is one adapter and its registration.
#[derive(Clone, Copy)]
pub struct Harnesses {
    pub krate: &'static str,
    pub modules: Names,
    pub registered_in: Names,
}

/// What only a crate's platform code may use.
#[derive(Clone, Copy)]
pub struct Platform {
    pub krate: &'static str,
    pub directory: &'static str,
    pub only_there: &'static str,
    pub instead: &'static str,
}

pub const RULES: Rules = Rules {
    forbidden_dependencies: &[
        // Meridian Flow's runner will use the engine too, without any of these.
        (
            "crates/meridian-engine",
            &["meridian", "meridian-sync", "rusqlite", "tokio", "xtask"],
        ),
    ],
    pure_files: &[
        "crates/meridian-engine/src/acp.rs",
        "crates/meridian-engine/src/adapter.rs",
        "crates/meridian-engine/src/agy.rs",
        "crates/meridian-engine/src/agy/policy.rs",
        "crates/meridian-engine/src/agy/rules.rs",
        "crates/meridian-engine/src/claude.rs",
        "crates/meridian-engine/src/claude/policy.rs",
        "crates/meridian-engine/src/codex.rs",
        "crates/meridian-engine/src/codex/approvals.rs",
        "crates/meridian-engine/src/codex/policy.rs",
        "crates/meridian-engine/src/contract.rs",
        "crates/meridian-engine/src/core.rs",
        "crates/meridian-engine/src/events.rs",
        "crates/meridian-engine/src/fake.rs",
        "crates/meridian-engine/src/opencode.rs",
        "crates/meridian-engine/src/opencode/rest.rs",
        "crates/meridian-engine/src/pi.rs",
        "crates/meridian-engine/src/policy.rs",
        "crates/meridian-engine/src/tui/agy.rs",
        "crates/meridian-engine/src/tui/claude.rs",
        "crates/meridian-engine/src/tui/codex.rs",
        "crates/meridian-engine/src/tui/agy/talk.rs",
        "crates/meridian-engine/src/tui/codex/talk.rs",
        "crates/meridian-engine/src/tui/opencode.rs",
        "crates/meridian-engine/src/tui/opencode/gate.rs",
        "crates/meridian-engine/src/tui/opencode/talk.rs",
        "crates/meridian-engine/src/tui/pi.rs",
        "crates/meridian/src/config/schema.rs",
        "crates/meridian/src/daemon/peers.rs",
        "crates/meridian/src/daemon/state.rs",
        "crates/meridian/src/hub/circuit.rs",
        "crates/meridian/src/hub/frame.rs",
        "crates/meridian/src/hub/keys.rs",
        "crates/meridian/src/hub/log.rs",
        "crates/meridian/src/hub/presence.rs",
        "crates/meridian/src/hub/retry.rs",
        "crates/meridian/src/shim/chat.rs",
    ],
    impure_paths: &[
        "libc",
        "rusqlite",
        "std::env",
        "std::fs",
        "std::net",
        "std::os",
        "std::process",
        "std::thread",
        "tokio",
        "windows_sys",
    ],
    harnesses: Harnesses {
        krate: "crates/meridian-engine",
        modules: &["acp", "agy", "claude", "codex", "fake", "opencode", "pi"],
        registered_in: &["adapter.rs", "lib.rs", "tui.rs"],
    },
    // `platform::rename` waits for a virus scanner that holds the file; the standard one fails.
    platform: Platform {
        krate: "crates/meridian",
        directory: "platform/",
        only_there: "fs::rename",
        instead: "platform::rename",
    },
    layers: &[
        (
            "crates/meridian-engine",
            &[
                ("conversation", &["core"]),
                ("registered CLIs", &["adapter", "setup"]),
                ("a person's TUI", &["tui"]),
                (
                    "CLIs",
                    &[
                        "acp", "agy", "claude", "codex", "fake", "opencode", "pi", "unknown",
                    ],
                ),
                ("connections to CLIs", &["connection", "http"]),
                ("adapter contract", &["contract"]),
                ("what a conversation says", &["transcript"]),
                ("what a CLI is started in", &["surroundings"]),
                ("events", &["events"]),
                ("starting and cleaning up", &["lib"]),
                ("system", &["platform", "resolve"]),
                (
                    "records and a CLI's own files",
                    &["own_files", "record", "windows_process"],
                ),
                ("what an agent may do", &["policy"]),
            ],
        ),
        (
            "crates/meridian",
            &[
                ("command line", &["main"]),
                (
                    "terminal, hooks and tool",
                    &[
                        "attach",
                        "bridge",
                        "chat",
                        "hook",
                        "hub_commands",
                        "mars_command",
                        "mcp",
                    ],
                ),
                (
                    "commands",
                    &[
                        "command",
                        "confirm",
                        "listing",
                        "sent",
                        "session_log",
                        "session_search",
                    ],
                ),
                ("asking the daemon", &["client"]),
                ("asking a person", &["person", "review"]),
                ("long-lived programs", &["daemon", "shim"]),
                ("the hub and the service", &["hub", "service"]),
                ("operation registry", &["registry"]),
                ("what is said", &["wire"]),
                ("config and mars", &["config", "mars"]),
                (
                    "callers, IDs, this machine and the running file",
                    &["ids", "image", "limits", "machine"],
                ),
                ("git's files", &["git"]),
                ("reading what others keep", &["python", "transcripts"]),
                (
                    "where an agent works, what it may do, and what a CLI keeps",
                    &["places", "policy_file", "stores"],
                ),
                ("reading for an agent", &["files"]),
                ("which version a CLI is", &["version"]),
                ("connections and the home", &["transport"]),
                ("text for a terminal", &["plain"]),
                ("shim lock and detaching", &["lib"]),
                ("system", &["platform"]),
            ],
        ),
    ],
    allowed_upward_imports: &[
        (
            "crates/meridian-engine",
            &[
                // `EngineError`, `AttemptSpec` and `LaunchMode` are declared in lib.rs.
                (
                    "platform -> lib",
                    &[
                        "crates/meridian-engine/src/platform/mod.rs",
                        "crates/meridian-engine/src/platform/unix.rs",
                        "crates/meridian-engine/src/platform/windows.rs",
                    ],
                ),
                ("record -> lib", &["crates/meridian-engine/src/record.rs"]),
                ("resolve -> lib", &["crates/meridian-engine/src/resolve.rs"]),
            ],
        ),
        (
            "crates/meridian",
            &[
                // The registry value that marks a boot is a `transport::random_id`.
                (
                    "platform -> transport",
                    &["crates/meridian/src/platform/windows.rs"],
                ),
            ],
        ),
    ],
    allowed_cycle_members: &[
        (
            "crates/meridian-engine",
            &["lib", "platform", "record", "resolve"],
        ),
        ("crates/meridian", &["lib", "platform", "transport"]),
    ],
};
