//! Pi's TUI. Meridian's extension tells which conversation is on its screen, by the same hook as Claude's.

use super::TuiRequest;

/// The person's own arguments go after these.
pub(super) fn args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    // Pi shows the name of the file at each start.
    let extension = request.plugins.join("pi").join("meridian-next.ts");
    let extension = extension.to_str();
    let extension = extension.ok_or("Meridian's home has a path that isn't UTF-8")?;
    let session = request.native_id.map(|native_id| {
        // The first is refused where there is no such session, and the second warns when it begins one.
        let option = match request.is_resume {
            true => "--session",
            false => "--session-id",
        };
        [option, native_id]
    });
    let model = request.model.map(|model| ["--model", model]);
    let ours = [Some(["--extension", extension]), session, model];
    let args = ours.into_iter().flatten().flatten().map(str::to_owned);
    Ok(args.chain(request.passed.iter().cloned()).collect())
}

/// Where Pi keeps its sessions is `<one for each working directory>/<time>_<ID>.jsonl`.
pub(super) fn is_transcript(name: &str, native_id: &str) -> bool {
    let id = name
        .strip_suffix(".jsonl")
        .and_then(|it| it.split_once('_'));
    id.is_some_and(|(_, id)| id == native_id)
}
