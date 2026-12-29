//! Text for a person's terminal. Some of it is another machine's, or what an agent wrote there, and a terminal does what
//! control characters say. **All of it goes through here**, whoever wrote it; the JSON has it as it came.

use std::io::Write;

/// With line breaks and tabs.
pub fn plain(text: &str) -> String {
    text.replace(|it: char| it.is_control() && !matches!(it, '\n' | '\t'), "")
}

/// For a place where it can't begin another line, and make up a row there.
pub fn plain_line(text: &str) -> String {
    plain(&text.replace(['\n', '\t'], " "))
}

/// To stderr. When nobody reads that any more, `eprintln!` would end the command, with an exit code of its own.
pub fn aside(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}
