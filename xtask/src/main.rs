//! The checks that hold the Rust crates, their guides and their models together.

mod check_context;
mod check_layers;
mod check_specs;
mod json;
mod layers;
mod repo;
mod rust_symbols;
mod sha256;

use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
usage: cargo xtask <command>

  check                               check-layers, check-context and check-specs
  check-layers [--edges]              the crates' dependencies, purity and module layers
                                      (xtask/src/layers.rs); --edges prints the module graph
  check-context [--base <ref>]        the guides' links, and names the branch removed since
                                      <ref>; origin/main if it is there
  check-specs [--all] [--verify]      the Quint models against the code they describe; runs those
                                      the branch touches, or --all; --verify adds Apalache, which
                                      takes minutes and needs Java
  spec-approve <name> [--no-verify]   record that a model and its code were compared as they are now
";

/// `Ok(false)` is a check that found problems and printed them; `Err` is one that couldn't run.
type Outcome = Result<bool, String>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let [] | ["-h" | "--help" | "help"] = args[..] {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let root = match repo::root() {
        Ok(root) => root,
        Err(error) => {
            eprintln!("xtask: {error}");
            return ExitCode::from(2);
        }
    };
    match run(&root, &args) {
        Some(code) => ExitCode::from(code),
        None => {
            eprint!("xtask: can't read `{}`\n{USAGE}", args.join(" "));
            ExitCode::from(2)
        }
    }
}

/// The exit code, or `None` for arguments that no command takes.
fn run(root: &Path, args: &[&str]) -> Option<u8> {
    let (command, options) = args.split_first()?;
    let has = |flag| options.contains(&flag);
    let only = |known: &[&str]| options.iter().all(|it| known.contains(it));
    let outcome = match (*command, options) {
        ("check", []) => {
            let checks: [&[&str]; 3] = [&["check-layers"], &["check-context"], &["check-specs"]];
            return checks.iter().filter_map(|check| run(root, check)).max();
        }
        ("check-layers", _) if only(&["--edges"]) => check_layers::run(root, has("--edges")),
        ("check-context", []) => check_context::run(root, None),
        ("check-context", ["--base", base]) => check_context::run(root, Some(base)),
        ("check-specs", _) if only(&["--all", "--verify"]) => {
            check_specs::run(root, has("--all"), has("--verify"))
        }
        ("spec-approve", [name] | [name, "--no-verify"] | ["--no-verify", name])
            if !name.starts_with('-') =>
        {
            check_specs::approve(root, name, !has("--no-verify"))
        }
        _ => return None,
    };
    Some(match outcome {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            eprintln!("{command}: {error}");
            2
        }
    })
}
