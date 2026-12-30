//! Asking whoever sits at the terminal.

use std::io::{self, IsTerminal, Write};

/// Whether somebody can be asked: they see what goes to stderr, and what they type comes from stdin. **Only for the command line**: on
/// Windows this waits for another thread's read of stdin to end, and the MCP server always has one.
pub fn is_here() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// `None` at the end of the input.
pub fn answer(question: &str) -> io::Result<Option<String>> {
    let mut out = io::stderr();
    write!(out, "{question}")?;
    out.flush()?;
    let mut answer = String::new();
    let length = io::stdin().read_line(&mut answer)?;
    // What follows begins a line of its own.
    writeln!(out, "{}", if length == 0 { "\n" } else { "" })?;
    Ok((length > 0).then(|| answer.trim().to_lowercase()))
}
