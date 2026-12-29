//! Pi's TUI. Meridian's extension tells which conversation is on its screen, by the same hook as Claude's.

use super::{CHAT, Instructions, Plugin, Sessions, Tui, TuiRequest, utf8};
use crate::pi::Pi;
use std::path::{Path, PathBuf};

/// Pi shows this name at each start.
const EXTENSION: &str = "meridian-next.ts";
const FILES: [(&str, &str); 2] = [
    (EXTENSION, include_str!("../../clients/pi/meridian-next.ts")),
    ("chat.ts", CHAT),
];

/// It names a new session itself, and warns of an ID that it doesn't know.
impl Tui for Pi {
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        let extension = request.plugin.map(|it| it.join(EXTENSION));
        let extension = extension.as_deref().map(utf8).transpose()?;
        let session = request.native_id.map(|native_id| {
            // The first is refused where there is no such session, and the second warns when it begins one.
            let option = match request.is_resume {
                true => "--session",
                false => "--session-id",
            };
            [option, native_id]
        });
        let model = request.model.map(|model| ["--model", model]);
        let ours = [extension.map(|it| ["--extension", it]), session, model];
        let args = ours.into_iter().flatten().flatten().map(str::to_owned);
        Ok(args.chain(request.passed.iter().cloned()).collect())
    }

    /// The text of a file, if there is one with that name.
    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::ByOption("--append-system-prompt"))
    }

    fn plugin(&self) -> Option<Plugin> {
        Some(Plugin {
            files: &FILES,
            program: "program.ts",
        })
    }

    fn has_hook(&self) -> bool {
        true
    }

    /// One that Pi's settings put elsewhere isn't found, and Pi then opens it all the same: it knows it by its ID.
    fn sessions(&self, home: &Path, set: &dyn Fn(&str) -> Option<PathBuf>) -> Option<Sessions> {
        let sessions = set("PI_CODING_AGENT_SESSION_DIR");
        let by_project = sessions.is_none();
        let directory = sessions.unwrap_or_else(|| {
            let config = set("PI_CODING_AGENT_DIR");
            let config = config.unwrap_or_else(|| home.join(".pi").join("agent"));
            config.join("sessions")
        });
        Some(Sessions {
            directory,
            by_project,
            is_of: is_transcript,
        })
    }
}

/// `<time>_<ID>.jsonl`
fn is_transcript(name: &str, native_id: &str) -> bool {
    let id = name.strip_suffix(".jsonl");
    let id = id.and_then(|it| it.split_once('_'));
    id.is_some_and(|(_, id)| id == native_id)
}
