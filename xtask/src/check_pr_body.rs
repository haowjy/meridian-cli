//! Checks a pull request's body against `.github/PULL_REQUEST_TEMPLATE.md`, which says what each
//! section is for: this reads the required headings and the unfilled text from it.

use crate::json::Json;
use crate::markdown::prose;
use crate::repo::{basename, git, git_files, read};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const TEMPLATE: &str = ".github/PULL_REQUEST_TEMPLATE.md";
const CHANGELOG: &str = "## Changelog";
const SPAWN_COLUMNS: [&str; 4] = ["spawn", "agent", "model", "role"];

#[derive(Default)]
pub struct Options<'a> {
    /// A file, or `-` for standard input; without one, the body of the branch's open PR.
    body: Option<&'a str>,
    base: Option<&'a str>,
    head: Option<&'a str>,
    draft: bool,
}

impl<'a> Options<'a> {
    pub fn parse(args: &[&'a str]) -> Option<Options<'a>> {
        let mut options = Options::default();
        let mut args = args.iter().copied();
        while let Some(arg) = args.next() {
            match arg {
                "--draft" => options.draft = true,
                "--base" => options.base = Some(args.next()?),
                "--head" => options.head = Some(args.next()?),
                _ if options.body.is_none() && (arg == "-" || !arg.starts_with('-')) => {
                    options.body = Some(arg);
                }
                _ => return None,
            }
        }
        Some(options)
    }
}

struct PullRequest {
    body: String,
    base: String,
    draft: bool,
}

pub fn run(root: &Path, options: &Options) -> crate::Outcome {
    let pr = match options.body {
        Some(file) => PullRequest {
            body: read_body(file)?,
            base: "main".to_owned(),
            draft: false,
        },
        None => match open_pr(root) {
            Ok(pr) => pr,
            Err(reason) => {
                println!("check-pr-body: skipped: {reason}");
                return Ok(true);
            }
        },
    };
    let base = options.base.unwrap_or(&pr.base);
    let base = base.strip_prefix("origin/").unwrap_or(base);
    let specs = reapproved_specs(root, base, options.head.unwrap_or("HEAD"))?;

    let mut problems = body_problems(&read(root, TEMPLATE)?, &pr.body, base, &specs);
    problems.extend(changelog_problems(root, &pr.body)?);
    Ok(report(&problems, options.draft || pr.draft))
}

/// Whether the body passes; a draft always does.
fn report(problems: &[String], draft: bool) -> bool {
    if problems.is_empty() {
        println!("check-pr-body: OK");
        return true;
    }
    for problem in problems {
        eprintln!("check-pr-body: {problem}");
    }
    if draft {
        eprintln!("check-pr-body: fix these before the draft is ready for review");
    } else {
        eprintln!("Fill in every section of {TEMPLATE}; its comments say what each one needs.");
    }
    draft
}

/// The path is the caller's, so it is relative to where they are and not to the root.
fn read_body(file: &str) -> Result<String, String> {
    let mut body = String::new();
    let done = if file == "-" {
        std::io::stdin().read_to_string(&mut body)
    } else {
        std::fs::File::open(file).and_then(|mut it| it.read_to_string(&mut body))
    };
    done.map_err(|error| format!("{file}: {error}"))?;
    Ok(body)
}

/// The branch's open PR, or why there is none to check.
fn open_pr(root: &Path) -> Result<PullRequest, String> {
    let done = Command::new("gh")
        .args(["pr", "view", "--json", "body,isDraft,state,baseRefName"])
        .current_dir(root)
        .output()
        .map_err(|error| format!("can't run gh: {error}"))?;
    if !done.status.success() {
        let complaint = String::from_utf8_lossy(&done.stderr);
        return Err(complaint.lines().next().unwrap_or("gh failed").to_owned());
    }
    parse_pr(&String::from_utf8_lossy(&done.stdout))
}

fn parse_pr(text: &str) -> Result<PullRequest, String> {
    let pr = Json::parse(text)?;
    let state = pr.text("state")?;
    if state != "OPEN" {
        return Err(format!("the branch's PR is {}", state.to_lowercase()));
    }
    Ok(PullRequest {
        body: pr.text("body")?.to_owned(),
        base: pr.text("baseRefName")?.to_owned(),
        draft: matches!(pr.get("isDraft"), Some(Json::Bool(true))),
    })
}

/// The specs that the branch approved again: `check-specs` keeps an approval equal to its code, so
/// a new one means that the branch changed code the spec describes.
fn reapproved_specs(root: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    let commit = |name: &str| {
        let commit = format!("{name}^{{commit}}");
        git(root, &["rev-parse", "--verify", "--quiet", &commit])
            .map(|it| it.trim().to_owned())
            .map_err(|_| format!("git has no `{name}`; fetch it"))
    };
    let base = commit(&format!("origin/{base}")).or_else(|_| commit(base))?;
    let head = commit(head)?;
    let fork = git(root, &["merge-base", &base, &head])?;
    let fork = fork.trim();
    let diff = ["diff", "--name-only", "-z", "--no-renames", fork, &head];
    let manifests = git_files(root, &[&diff[..], &["--", "*.spec.json"]].concat())?;

    let approval = |commit: &str, manifest: &str| {
        let text = git(root, &["show", &format!("{commit}:{manifest}")]).ok()?;
        code_fingerprint(&text)
    };
    let reapproved = manifests.iter().filter(|manifest| {
        let now = approval(&head, manifest);
        now.is_some() && now != approval(fork, manifest)
    });
    let names = reapproved.filter_map(|it| basename(it).strip_suffix(".spec.json"));
    Ok(names.map(str::to_owned).collect())
}

fn code_fingerprint(manifest: &str) -> Option<String> {
    let manifest = Json::parse(manifest).ok()?;
    let fingerprint = manifest.get("approval")?.get("fingerprint")?;
    fingerprint.as_str().map(str::to_owned)
}

/// The release job renders the changelog with this script, so its rules are the ones that count.
fn changelog_problems(root: &Path, body: &str) -> Result<Vec<String>, String> {
    let failed = |error| format!("can't run python3 scripts/changelog-notes.py: {error}");
    let mut script = Command::new("python3")
        .args([
            "scripts/changelog-notes.py",
            "validate",
            "--notes-file",
            "-",
        ])
        .env("PYTHONUTF8", "1")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut stdin = script.stdin.take().expect("it is piped");
    stdin.write_all(body.as_bytes()).map_err(failed)?;
    drop(stdin);
    let done = script.wait_with_output().map_err(failed)?;
    if done.status.success() {
        return Ok(Vec::new());
    }
    let printed = String::from_utf8_lossy(&done.stderr);
    let problems: Vec<String> = printed
        .lines()
        .map(|line| {
            let problem = line.strip_prefix("error: ").unwrap_or(line);
            let problem = match problem.strip_prefix("stdin:") {
                Some(at_line) if at_line.starts_with(|it: char| it.is_ascii_digit()) => {
                    format!("line {at_line}")
                }
                Some(whole) => whole.trim_start().to_owned(),
                None => problem.to_owned(),
            };
            format!("{CHANGELOG}: {problem}")
        })
        .collect();
    if problems.is_empty() {
        return Err(format!(
            "python3 scripts/changelog-notes.py exited with {}",
            done.status
        ));
    }
    Ok(problems)
}

/// Everything but the changelog, whose script also says when it is missing or unfilled.
fn body_problems(template: &str, body: &str, base: &str, specs: &[String]) -> Vec<String> {
    let template = prose(template);
    let body = prose(body);
    let scaffold: HashSet<&str> = template.lines().map(str::trim).collect();
    let mut problems = Vec::new();
    let mut filled_section = |heading: &str| {
        let Some(lines) = section(&body, heading) else {
            problems.push(format!("{heading} is missing"));
            return None;
        };
        if lines
            .iter()
            .all(|it| it.is_empty() || scaffold.contains(it))
        {
            problems.push(format!(
                "{heading} has no text of its own outside code blocks; if it doesn't apply, write \
                 `None.` and why"
            ));
            return None;
        }
        Some(lines)
    };

    let mut found = Vec::new();
    let headings = template.lines().map(str::trim).filter(|it| is_heading(it));
    for heading in headings.filter(|it| *it != CHANGELOG) {
        if let Some(lines) = filled_section(heading) {
            found.push((heading, lines));
        }
    }
    for (heading, lines) in found {
        match heading {
            "## Changes" => {
                for table in tables(&lines) {
                    problems.extend(table_problems(heading, table));
                }
            }
            "## Verification" => {
                let missing = specs.iter().filter(|spec| !explains_spec(&lines, spec));
                problems.extend(missing.map(|spec| {
                    format!(
                        "{heading} needs a line `Spec {spec}: <why it still holds>`, since the \
                         branch changed code that spec describes"
                    )
                }));
            }
            "## References" => {
                problems.extend(references_problems(heading, &lines, base == "main"));
            }
            _ => {}
        }
    }
    problems
}

fn is_heading(line: &str) -> bool {
    line.starts_with("## ")
}

/// The trimmed lines under a heading, up to the next one.
fn section<'a>(page: &'a str, heading: &str) -> Option<Vec<&'a str>> {
    let mut lines = page.lines().map(str::trim);
    lines.find(|line| *line == heading)?;
    Some(lines.take_while(|line| !is_heading(line)).collect())
}

/// Each run of lines that start with `|`.
fn tables<'a>(lines: &'a [&'a str]) -> impl Iterator<Item = &'a [&'a str]> {
    let blocks = lines.split(|line| !line.starts_with('|'));
    blocks.filter(|block| !block.is_empty())
}

/// A table row's cells. A `|` splits cells in code too, as it does on GitHub, unless it is escaped.
fn cells(row: &str) -> Vec<&str> {
    let mut cells = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (at, char) in row.char_indices() {
        if char == '|' && !escaped {
            cells.push(row[start..at].trim());
            start = at + 1;
        }
        escaped = char == '\\' && !escaped;
    }
    cells.push(row[start..].trim());
    // What is before the first `|`, and after a closing one, isn't a cell.
    cells.remove(0);
    if cells.last().is_some_and(|it| it.is_empty()) {
        cells.pop();
    }
    cells
}

fn is_separator(cell: &str) -> bool {
    let dashes = cell.strip_prefix(':').unwrap_or(cell);
    let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
    !dashes.is_empty() && dashes.bytes().all(|it| it == b'-')
}

fn without_marks(text: &str) -> String {
    text.replace(['*', '`'], "").trim().to_owned()
}

/// Text that the template left to be replaced.
fn is_placeholder(text: &str) -> bool {
    let text = without_marks(text);
    let inside = text.strip_prefix('<').and_then(|it| it.strip_suffix('>'));
    inside.is_some_and(|it| !it.contains(['<', '>']))
        || text.contains("+N / -N")
        || text.contains("(N files)")
}

fn table_problems(heading: &str, table: &[&str]) -> Vec<String> {
    let columns = cells(table[0]).len();
    let separator = table.get(1).map(|it| cells(it)).unwrap_or_default();
    if separator.len() != columns || !separator.iter().all(|it| is_separator(it)) {
        return vec![format!(
            "{heading}: the table needs a `|---|` line with {columns} columns under its header: {}",
            table[0]
        )];
    }
    if table.len() == 2 {
        return vec![format!("{heading}: the table has no rows")];
    }
    let mut problems = Vec::new();
    for row in &table[2..] {
        let cells = cells(row);
        // The totals have no number, reason or path of their own.
        let is_total = cells
            .iter()
            .any(|it| without_marks(it).starts_with("Total"));
        let problem = if cells.len() != columns {
            format!("has {} cells for {columns} columns", cells.len())
        } else if cells.iter().any(|it| is_placeholder(it)) {
            "still has the template's placeholders".to_owned()
        } else if !is_total && cells.iter().any(|it| it.is_empty()) {
            "has an empty cell".to_owned()
        } else {
            continue;
        };
        problems.push(format!("{heading}: a table row {problem}: {row}"));
    }
    problems
}

fn references_problems(heading: &str, lines: &[&str], needs_spawns: bool) -> Vec<String> {
    let is_spawn_table = |table: &[&str]| {
        let header = cells(table[0]).into_iter().map(without_marks);
        header.map(|it| it.to_lowercase()).eq(SPAWN_COLUMNS)
    };
    let mut names_a_spawn = lines.iter().any(|line| says_no_spawns(line));
    let mut problems = Vec::new();
    for table in tables(lines) {
        let found = table_problems(heading, table);
        let valid = found.is_empty();
        problems.extend(found);
        if valid && is_spawn_table(table) {
            names_a_spawn |= table.iter().skip(2).any(|row| {
                let cells = cells(row);
                cells.len() == SPAWN_COLUMNS.len()
                    && has_spawn_id(cells[0])
                    && cells.iter().all(|it| has_words(it))
            });
        }
    }
    if needs_spawns && !names_a_spawn && problems.is_empty() {
        problems.push(format!(
            "{heading} of a PR into main needs a `| Spawn | Agent | Model | Role |` table with a \
             filled `p<digits>` row, or a line `Spawns: none — <reason>`"
        ));
    }
    problems
}

fn has_words(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

fn has_spawn_id(cell: &str) -> bool {
    let mut words = cell.split(|it: char| !it.is_alphanumeric());
    words.any(|word| {
        let digits = word.strip_prefix('p').unwrap_or_default();
        !digits.is_empty() && digits.bytes().all(|it| it.is_ascii_digit())
    })
}

/// What follows `name:`, in any case, on a line that may be a list item or have marks.
fn after_label(line: &str, name: &str) -> Option<String> {
    let line = without_marks(line);
    let line = line.strip_prefix("- ").unwrap_or(&line);
    let (label, rest) = line.split_once(':')?;
    let words = label.split_whitespace().map(str::to_lowercase);
    let name = name.split_whitespace().map(str::to_lowercase);
    words.eq(name).then(|| rest.trim().to_owned())
}

/// `Spawns: none — <reason>`; other punctuation does too.
fn says_no_spawns(line: &str) -> bool {
    let Some(claim) = after_label(line, "Spawns") else {
        return false;
    };
    let word_end = claim.find(|it: char| !it.is_alphanumeric());
    let (none, reason) = claim.split_at(word_end.unwrap_or(claim.len()));
    let reason = reason.trim_start();
    let reason = reason.strip_prefix(['—', '–', '-', ':', ',', '.', '(']);
    none.eq_ignore_ascii_case("none")
        && reason.is_some_and(|it| has_words(it) && !is_placeholder(it))
}

fn explains_spec(lines: &[&str], spec: &str) -> bool {
    let label = format!("Spec {spec}");
    let mut reasons = lines.iter().filter_map(|line| after_label(line, &label));
    reasons.any(|it| has_words(&it) && !is_placeholder(&it))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE_TEXT: &str = include_str!("../../.github/PULL_REQUEST_TEMPLATE.md");

    const BODY: &str = "\
## Changelog

None. A development check only.

## Why
Bodies drifted from the template. <!-- a comment -->

## Examples
None. No user sees it.

## Benchmarks
None. Nothing a user runs changed.

## Design decisions
None. It copies another repository's check.

## Changes

| # | Part | Why it's here | Key paths | Source | Tests | Docs |
|---|---|---|---|---:|:---:|---|
| 1 | Check | `a \\| b` | `xtask/` | +1 / -0 | +1 / -0 | - |
| | **Total (2 files)** | | | **+1 / -0** | **+1 / -0** | |

## Compatibility and risk
None. Development only.

## Verification
- Checked live: ran it.

## Deferred
None.

## References
- Work item: Direct maintenance.

| Spawn | Agent | Model | Role |
|---|---|---|---|
| c1 | lead | m | planned it |
| `p12` | coder | m | wrote it |
";

    const SPAWN_TABLE: &str = "\
| Spawn | Agent | Model | Role |
|---|---|---|---|
| c1 | lead | m | planned it |
| `p12` | coder | m | wrote it |";

    fn problems_of(body: &str) -> Vec<String> {
        body_problems(TEMPLATE_TEXT, body, "main", &[])
    }

    /// The one problem of the body after a replacement, or an empty text.
    fn problem_with(from: &str, to: &str) -> String {
        assert!(BODY.contains(from), "{from}");
        let mut problems = problems_of(&BODY.replace(from, to));
        assert!(problems.len() <= 1, "{problems:?}");
        problems.pop().unwrap_or_default()
    }

    #[test]
    fn a_filled_body_passes() {
        assert_eq!(problems_of(BODY), [""; 0]);
        assert_eq!(problems_of(&BODY.replace('\n', "\r\n")), [""; 0]);
    }

    #[test]
    fn the_template_itself_fails_in_every_section() {
        let template = prose(TEMPLATE_TEXT);
        let headings = template.lines().filter(|it| is_heading(it)).count();
        assert_eq!(headings, 10);
        let headings = headings - 1; // The changelog has its own check.
        let problems = problems_of(TEMPLATE_TEXT);
        assert_eq!(problems.len(), headings, "{problems:?}");
        assert_eq!(problems_of("").len(), headings);
    }

    #[test]
    fn a_missing_and_an_unfilled_section_fail() {
        let missing = problem_with("## Why\n", "## Whys\n");
        assert_eq!(missing, "## Why is missing");
        let unfilled = problem_with("- Checked live: ran it.", "- Checked live:\n- Gates:");
        assert!(unfilled.starts_with("## Verification has no text"));
        // A heading inside a fence or a comment is no section.
        let fenced = problem_with("## Deferred\nNone.\n", "```\n## Deferred\nNone.\n```\n");
        assert_eq!(fenced, "## Deferred is missing");
    }

    #[test]
    fn a_malformed_changes_table_fails() {
        let separator = "|---|---|---|---|---:|:---:|---|\n";
        assert!(problem_with(separator, "").contains("needs a `|---|` line with 7 columns"));
        assert!(problem_with(separator, "|---|\n").contains("needs a `|---|` line"));
        assert!(problem_with("`a \\| b`", "`a | b`").contains("has 8 cells for 7 columns"));
        assert!(problem_with("| Check |", "| |").contains("has an empty cell"));
        for (from, to) in [
            ("Check", "<part>"),
            ("`xtask/`", "`<path>`"),
            ("| +1 / -0 | +1 / -0 | -", "| +N / -N | +1 / -0 | -"),
            ("(2 files)", "(N files)"),
        ] {
            assert!(problem_with(from, to).contains("placeholders"), "{to}");
        }
    }

    #[test]
    fn a_pr_into_main_names_its_spawns() {
        let without = |to: &str| problem_with(SPAWN_TABLE, to);
        assert!(without("").contains("needs a `| Spawn |"));
        assert!(without("- p12 coder").contains("needs a `| Spawn |"));
        assert!(problem_with("| `p12` |", "| c2 |").contains("needs a `| Spawn |"));
        assert!(problem_with("| wrote it |", "| - |").contains("needs a `| Spawn |"));
        assert!(problem_with("| wrote it |", "| <role> |").contains("placeholders"));
        assert!(
            problem_with("| `p12` | coder | m | wrote it |", "|").contains("has 0 cells for 4")
        );
        let other_base = body_problems(
            TEMPLATE_TEXT,
            &BODY.replace(SPAWN_TABLE, ""),
            "release/v1.0.0",
            &[],
        );
        assert_eq!(other_base, [""; 0]);
        let placeholder_on_other_base = body_problems(
            TEMPLATE_TEXT,
            &BODY.replace(
                "| `p12` | coder | m | wrote it |",
                "| <id> | <agent> | <model> | <role> |",
            ),
            "release/v1.0.0",
            &[],
        );
        assert_eq!(placeholder_on_other_base.len(), 1);
        assert!(placeholder_on_other_base[0].contains("placeholders"));
    }

    #[test]
    fn a_pr_without_spawns_says_why() {
        for claim in [
            "Spawns: none — direct edit by owner.",
            "- **Spawns:** None. Direct edit.",
            "Spawns: none (direct edit)",
        ] {
            assert_eq!(problem_with(SPAWN_TABLE, claim), "", "{claim}");
        }
        for claim in ["Spawns: none", "Spawns: none —", "Spawns: none — <reason>"] {
            assert_ne!(problem_with(SPAWN_TABLE, claim), "", "{claim}");
        }
    }

    #[test]
    fn a_new_approval_needs_its_reason() {
        let specs = ["shim_protocol".to_owned()];
        let check = |line: &str| {
            let body = BODY.replace("ran it.", &format!("ran it.\n{line}"));
            body_problems(TEMPLATE_TEXT, &body, "main", &specs).len()
        };
        assert_eq!(check("Spec shim_protocol: the states are the same."), 0);
        assert_eq!(check("- Spec `shim_protocol`: the states are the same."), 0);
        assert_eq!(check(""), 1);
        assert_eq!(check("Spec shim_protocol:"), 1);
        assert_eq!(check("Spec shim_protocol: <why it still holds>"), 1);
        assert_eq!(check("Spec shim: the states are the same."), 1);
    }

    #[test]
    fn a_spec_is_reapproved_when_its_code_fingerprint_changes() {
        let folder = std::env::temp_dir().join(format!("check-pr-body-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let git = |args: &[&str]| git(&folder, args).unwrap();
        let commit = |files: &[(&str, &str)]| {
            for (name, fingerprint) in files {
                let manifest = format!(r#"{{"approval": {{"fingerprint": "{fingerprint}"}}}}"#);
                std::fs::write(folder.join(format!("{name}.spec.json")), manifest).unwrap();
            }
            git(&["add", "."]);
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let commit = ["-c", "commit.gpgsign=false", "commit", "-qm", "x"];
            git(&[&who[..], &commit].concat());
        };
        git(&["init", "-q", "-b", "main"]);
        commit(&[("changed", "1"), ("same", "1"), ("removed", "1")]);
        git(&["switch", "-qc", "topic"]);
        std::fs::remove_file(folder.join("removed.spec.json")).unwrap();
        commit(&[
            ("changed", "2"),
            ("same", "1\", \"specFingerprint\": \"2"),
            ("new", "1"),
        ]);

        let specs = reapproved_specs(&folder, "main", "topic");
        let unknown = reapproved_specs(&folder, "gone", "topic");
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(specs.unwrap(), ["changed", "new"]);
        assert_eq!(unknown.unwrap_err(), "git has no `gone`; fetch it");
    }

    // `python3` is what Linux and macOS call it.
    #[cfg(unix)]
    #[test]
    fn the_changelog_follows_the_release_jobs_rules() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let check = |entry: &str| {
            let body = BODY.replace("None. A development check only.", entry);
            changelog_problems(root, &body).unwrap()
        };
        assert_eq!(check("None. A development check only."), [""; 0]);
        assert_eq!(
            check("### Upgrade notes\n- Näher.\n\n### Fixed\n- A.\n  B."),
            [""; 0]
        );
        for unfilled in [TEMPLATE_TEXT, ""] {
            assert_eq!(changelog_problems(root, unfilled).unwrap().len(), 1);
        }
        for wrong in ["None.", "- Fixed: a", "### Fixes\n- a", "### Fixed\na"] {
            let problems = check(wrong);
            assert!(!problems.is_empty(), "{wrong}");
            assert!(
                problems[0].starts_with("## Changelog: line "),
                "{problems:?}"
            );
        }
    }

    #[test]
    fn only_a_ready_pr_fails() {
        let problems = ["wrong".to_owned()];
        assert!(!report(&problems, false));
        assert!(report(&problems, true));
        assert!(report(&[], false));
    }

    #[test]
    fn reads_the_open_pr() {
        let pr = |state: &str| {
            parse_pr(&format!(
                r###"{{"baseRefName":"main","body":"## Why\r\nx","isDraft":true,"state":"{state}"}}"###
            ))
        };
        let open = pr("OPEN").unwrap();
        assert_eq!(
            (open.body.as_str(), open.base.as_str()),
            ("## Why\r\nx", "main")
        );
        assert!(open.draft);
        assert_eq!(pr("MERGED").err().unwrap(), "the branch's PR is merged");
    }

    #[test]
    fn reads_the_arguments() {
        let options = Options::parse(&["-", "--base", "main", "--draft"]).unwrap();
        assert_eq!((options.body, options.base), (Some("-"), Some("main")));
        assert!(options.draft && options.head.is_none());
        assert!(Options::parse(&["a.md", "b.md"]).is_none());
        assert!(Options::parse(&["--base"]).is_none());
        assert!(Options::parse(&["--all"]).is_none());
    }
}
