//! Fails when the code a Quint model describes, or the model, changed since `spec-approve` last
//! recorded them together, and runs the models the branch touches.

use crate::json::Json;
use crate::repo::{self, dirname, git, git_files, join};
use crate::rust_symbols::{hash_symbol, is_word, quoted};
use crate::sha256;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

// `rust.yml` fetches the evaluator this release names; change both together.
const QUINT_PACKAGE: &str = "@informalsystems/quint@0.35.1";
const SHOWN_LINES: usize = 80;

/// A `specs/<name>.spec.json`. It names its models relative to itself, and its targets' files relative
/// to the repository; here both are relative to the repository.
#[derive(Clone)]
struct Spec {
    name: String,
    manifest_path: String,
    manifest: Json,
    model: String,
    extra_specs: Vec<String>,
    tests: Option<String>,
    targets: Vec<Target>,
}

#[derive(Clone)]
struct Target {
    file: String,
    symbols: Vec<String>,
}

impl Spec {
    fn parse(name: &str, text: &str) -> Result<Spec, String> {
        let manifest = Json::parse(text)?;
        let from_root = |model: &str| join("specs", model);
        let extra_specs = match manifest.get("extraSpecs") {
            Some(_) => manifest.texts("extraSpecs")?,
            None => Vec::new(),
        };
        let tests = manifest.get("tests").map(|it| it.text("spec"));
        let targets = manifest.list("targets")?.iter().map(|target| {
            Ok(Target {
                file: target.text("file")?.to_owned(),
                symbols: owned(target.texts("symbols")?),
            })
        });
        Ok(Spec {
            name: name.to_owned(),
            manifest_path: format!("specs/{name}.spec.json"),
            model: from_root(manifest.text("spec")?),
            extra_specs: extra_specs.into_iter().map(from_root).collect(),
            tests: tests.transpose()?.map(from_root),
            targets: targets.collect::<Result<_, String>>()?,
            manifest,
        })
    }

    /// The model's files, each once.
    fn models(&self) -> Vec<&str> {
        let mut models = vec![self.model.as_str()];
        models.extend(self.extra_specs.iter().map(String::as_str));
        models.extend(self.tests.as_deref());
        let mut seen = HashSet::new();
        models.retain(|it| seen.insert(*it));
        models
    }
}

fn owned(texts: Vec<&str>) -> Vec<String> {
    texts.into_iter().map(str::to_owned).collect()
}

fn discover(root: &Path) -> Result<Vec<Spec>, String> {
    let failed = |error| format!("specs: {error}");
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root.join("specs")).map_err(failed)? {
        let file = entry.map_err(failed)?.file_name();
        names.extend(
            file.to_string_lossy()
                .strip_suffix(".spec.json")
                .map(str::to_owned),
        );
    }
    names.sort();
    let specs = names.iter().map(|name| {
        let file = format!("specs/{name}.spec.json");
        let text = repo::read(root, &file)?;
        Spec::parse(name, &text).map_err(|error| format!("{file}: {error}"))
    });
    specs.collect()
}

/// A model without its comments and layout.
fn normalize_quint(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let comment = if rest.starts_with("//") {
            Some(rest.find('\n').unwrap_or(rest.len()))
        } else if let Some(inside) = rest.strip_prefix("/*") {
            inside.find("*/").map(|end| end + 4)
        } else {
            None
        };
        let length = comment.or_else(|| quoted(rest)).unwrap_or(first.len_utf8());
        out.push_str(if comment.is_some() {
            " "
        } else {
            &rest[..length]
        });
        rest = &rest[length..];
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The `e` of each `import x.* from "e"` in a normalized model.
fn imports_in(model: &str) -> impl Iterator<Item = &str> {
    let mut parts = model.split("from \"");
    let mut before = parts.next().unwrap_or_default();
    parts.filter_map(move |part| {
        let is_import = !before.ends_with(is_word);
        before = part;
        part.split_once('"')
            .map(|it| it.0)
            .filter(|it| is_import && !it.is_empty())
    })
}

/// What an approval records: a hash of every target symbol, of those together, and of the models.
struct Fingerprints {
    /// In the order of the targets.
    symbols: Vec<(String, String)>,
    code: String,
    models: String,
}

fn combined<'a>(hashes: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let sorted: BTreeMap<&str, &str> = hashes.collect();
    let lines: Vec<String> = sorted
        .iter()
        .map(|(key, it)| format!("{key}={it}"))
        .collect();
    sha256::hex(&lines.join("\n"))
}

/// The fingerprints, or all that keeps them from being complete. `read` returns a file's text, or
/// `None` when there is none.
fn fingerprints(
    spec: &Spec,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<Fingerprints, Vec<String>> {
    let mut errors = Vec::new();
    let mut symbols = Vec::new();
    for Target {
        file,
        symbols: names,
    } in &spec.targets
    {
        let Some(source) = read(file) else {
            errors.push(format!("missing target file: {file}"));
            continue;
        };
        for name in names {
            match hash_symbol(&source, name) {
                Ok(Some(hash)) => symbols.push((format!("{file}#{name}"), hash)),
                Ok(None) => errors.push(format!("missing target symbol: {file}#{name}")),
                Err(error) => {
                    errors.push(format!("{file}: {error}"));
                    break;
                }
            }
        }
    }

    let files = spec.models();
    let mut models = Vec::new();
    for file in &files {
        let Some(source) = read(file) else {
            errors.push(format!("missing model: {file}"));
            continue;
        };
        let model = normalize_quint(&source);
        models.push((*file, sha256::hex(&model)));
        for imported in imports_in(&model) {
            let target = format!("{}.qnt", join(dirname(file), imported));
            if !files.contains(&target.as_str()) {
                errors.push(format!("{file} imports {target}: add it to extraSpecs"));
            }
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Fingerprints {
        code: combined(
            symbols
                .iter()
                .map(|(key, hash)| (key.as_str(), hash.as_str())),
        ),
        models: combined(models.iter().map(|(file, hash)| (*file, hash.as_str()))),
        symbols,
    })
}

/// What differs between a manifest's approval and the files now, or an empty list.
fn find_drift(spec: &Spec, read: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let current = match fingerprints(spec, read) {
        Ok(current) => current,
        Err(errors) => return errors,
    };
    let approved = |key: &str| spec.manifest.get("approval").and_then(|it| it.get(key));
    let mut recorded: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    if let Some(Json::Object(symbols)) = approved("symbols") {
        recorded.extend(
            symbols
                .iter()
                .map(|(key, hash)| (key.as_str(), hash.as_str())),
        );
    }
    let now: BTreeMap<&str, &str> = current
        .symbols
        .iter()
        .map(|(key, hash)| (key.as_str(), hash.as_str()))
        .collect();
    let keys: BTreeSet<&str> = recorded.keys().chain(now.keys()).copied().collect();
    let mut drift: Vec<String> = keys
        .into_iter()
        .filter(|key| recorded.get(key).copied().flatten() != now.get(key).copied())
        .map(|key| format!("code changed since the approval: {key}"))
        .collect();
    let is_approved = |key, hash: &str| approved(key).and_then(Json::as_str) == Some(hash);
    if !is_approved("fingerprint", &current.code) && drift.is_empty() {
        drift.push("the approval's code fingerprint doesn't match its symbols".to_owned());
    }
    if !is_approved("specFingerprint", &current.models) {
        let models = spec.models().join(", ");
        drift.push(format!("model changed since the approval: {models}"));
    }
    drift
}

/// `QUINT_BIN`, else the `quint` on `PATH`, else the pinned release through npx.
fn quint() -> Command {
    if let Some(quint) = std::env::var_os("QUINT_BIN").filter(|it| !it.is_empty()) {
        return Command::new(quint);
    }
    // npm's commands on Windows are `.cmd` files, which `Command` runs only by their full name.
    let (names, npx): (&[&str], _) = if cfg!(windows) {
        (&["quint.cmd", "quint.exe"], "npx.cmd")
    } else {
        (&["quint"], "npx")
    };
    let path: OsString = std::env::var_os("PATH").unwrap_or_default();
    for directory in std::env::split_paths(&path).filter(|it| !it.as_os_str().is_empty()) {
        for name in names {
            let quint = directory.join(name);
            if quint.is_file() {
                return Command::new(quint);
            }
        }
    }
    let mut command = Command::new(npx);
    command.args(["--yes", QUINT_PACKAGE]);
    command
}

fn run_quint(root: &Path, args: &[&str]) -> Result<(), String> {
    let mut command = quint();
    let done = command.args(args).current_dir(root).output();
    let done = done.map_err(|error| format!("can't run {:?}: {error}", command.get_program()))?;
    if done.status.success() {
        return Ok(());
    }
    let printed = [done.stdout, done.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    Err(format!("quint {} failed:\n{printed}", args.join(" "))
        .trim_end()
        .to_owned())
}

/// Both of `quint verify`'s backends run on Java. Without it quint fails and prints nothing.
fn needs_java() -> Result<(), String> {
    let found = Command::new("java").arg("-version").output();
    if found.is_ok_and(|it| it.status.success()) {
        return Ok(());
    }
    Err("the models can't be verified: there is no working `java` on PATH".to_owned())
}

/// What `quint verify` runs for a manifest. Apalache checks every history of the first `maxSteps`
/// steps, from the model's own `init`. With `"backend": "tlc"`, TLC visits every state there is, from
/// the `init` and with the `step` of a version that is small enough for that.
fn verification(manifest: &Json) -> Result<Vec<String>, String> {
    let verify = manifest.field("verify")?;
    match verify.get("backend").map(|_| verify.text("backend")) {
        None => Ok(vec![format!("--max-steps={}", verify.number("maxSteps")?)]),
        Some(Ok("tlc")) => Ok(vec![
            "--backend=tlc".to_owned(),
            format!("--init={}", verify.text("init")?),
            format!("--step={}", verify.text("step")?),
        ]),
        Some(Ok(other)) => Err(format!("verify: unknown backend `{other}`; there is: tlc")),
        Some(Err(error)) => Err(error),
    }
}

/// Runs the model: types, its scenarios, a random search for a broken invariant, and maybe `verification`.
/// Returns how many milliseconds that took.
fn run_model(root: &Path, spec: &Spec, verify: bool) -> Result<u128, String> {
    let started = Instant::now();
    let manifest = &spec.manifest;
    let model = spec.model.as_str();
    let main = format!("--main={}", manifest.text("main")?);
    let invariant = format!("--invariant={}", manifest.text("invariant")?);
    let search = [main.as_str(), &invariant, "--verbosity=1"];

    run_quint(root, &["typecheck", model])?;
    if let Some(tests) = &spec.tests {
        let samples = manifest.field("tests")?.number("maxSamples")?;
        run_quint(root, &["test", &format!("--max-samples={samples}"), tests])?;
    }
    let simulation = manifest.field("simulation")?;
    let samples = format!("--max-samples={}", simulation.number("maxSamples")?);
    let steps = format!("--max-steps={}", simulation.number("maxSteps")?);
    run_quint(
        root,
        &[&["run"], &search[..], &[&samples, &steps, model]].concat(),
    )?;
    if verify {
        needs_java()?;
        let how = verification(manifest)?;
        let how: Vec<&str> = how.iter().map(String::as_str).collect();
        let verified = run_quint(root, &[&["verify"], &search[..], &how, &[model]].concat());
        // Apalache's own files; there are none when it didn't start.
        let _ = std::fs::remove_dir_all(root.join("_apalache-out"));
        verified?;
    }
    Ok(started.elapsed().as_millis())
}

/// The branch's changed files, or `None` when that can't be told.
fn changed_files(root: &Path) -> Option<HashSet<String>> {
    let base = git(root, &["merge-base", "HEAD", "origin/main"]).ok()?;
    let tracked = ["diff", "--name-only", "-z", "--no-renames", base.trim()];
    let added = ["ls-files", "-z", "--others", "--exclude-standard"];
    let mut changed = git_files(root, &tracked).ok()?;
    changed.extend(git_files(root, &added).ok()?);
    Some(changed.into_iter().collect())
}

/// The approval is what the manifest's last commit recorded, so the diff starts there.
fn diff_since_approval(root: &Path, spec: &Spec, files: &[&str]) -> Option<String> {
    let log = ["log", "-1", "--format=%H", "--", &spec.manifest_path];
    let approved_at = git(root, &log).ok()?;
    let approved_at = Some(approved_at.trim()).filter(|it| !it.is_empty())?;
    let diff = git(root, &[&["diff", approved_at, "--"], files].concat()).ok()?;
    let lines: Vec<&str> = diff.trim_end().lines().collect();
    let mut shown = lines[..lines.len().min(SHOWN_LINES)].join("\n");
    if lines.len() > SHOWN_LINES {
        shown += &format!("\n... {} more lines", lines.len() - SHOWN_LINES);
    }
    Some(shown).filter(|it| !it.is_empty())
}

fn disk_reader(root: &Path) -> impl Fn(&str) -> Option<String> {
    |file| repo::read(root, file).ok()
}

pub fn run(root: &Path, all: bool, verify: bool) -> crate::Outcome {
    let changed = if all { None } else { changed_files(root) };
    let mut holds = true;
    for spec in discover(root)? {
        let name = &spec.name;
        let mut files = spec.models();
        files.extend(spec.targets.iter().map(|it| it.file.as_str()));
        let drift = find_drift(&spec, &disk_reader(root));
        if !drift.is_empty() {
            holds = false;
            let manifest = &spec.manifest_path;
            eprintln!("check-specs: {name} ({manifest}) needs a new approval");
            for line in drift {
                eprintln!("  - {line}");
            }
            if let Some(diff) = diff_since_approval(root, &spec, &files) {
                eprintln!("{diff}");
            }
            eprintln!(
                "Check that the model and the code still say the same, change what doesn't, then \
                 run:\n  cargo xtask spec-approve {name}"
            );
            continue;
        }
        files.push(&spec.manifest_path);
        let touched = changed
            .as_ref()
            .is_none_or(|changed| files.iter().any(|file| changed.contains(*file)));
        if !touched && !verify {
            println!("check-specs: {name} matches its approval (model not run: nothing changed)");
            continue;
        }
        match run_model(root, &spec, verify) {
            Ok(ms) => {
                println!("check-specs: {name} matches its approval and its model holds ({ms} ms)")
            }
            Err(error) => {
                holds = false;
                eprintln!("check-specs: {name}: {error}");
            }
        }
    }
    Ok(holds)
}

/// Records that a model and its code were compared as they are now, once the model holds.
pub fn approve(root: &Path, name: &str, verify: bool) -> crate::Outcome {
    let specs = discover(root)?;
    let Some(spec) = specs.iter().find(|it| it.name == name) else {
        let names: Vec<&str> = specs.iter().map(|it| it.name.as_str()).collect();
        return Err(format!("no spec `{name}`; there is: {}", names.join(", ")));
    };
    let current = fingerprints(spec, &disk_reader(root))
        .map_err(|errors| format!("{name} can't be approved:\n  - {}", errors.join("\n  - ")))?;
    let ms = run_model(root, spec, verify)?;
    println!("spec-approve: the model of {name} holds ({ms} ms)");

    let mut manifest = spec.manifest.clone();
    manifest.set("approval", approval(current));
    let file = &spec.manifest_path;
    std::fs::write(root.join(file), manifest.pretty() + "\n")
        .map_err(|error| format!("{file}: {error}"))?;
    println!("spec-approve: recorded in {file}");
    Ok(true)
}

fn approval(current: Fingerprints) -> Json {
    let symbols = current.symbols.into_iter();
    let symbols = symbols.map(|(key, hash)| (key, Json::String(hash)));
    Json::Object(vec![
        ("symbols".to_owned(), Json::Object(symbols.collect())),
        ("fingerprint".to_owned(), Json::String(current.code)),
        ("specFingerprint".to_owned(), Json::String(current.models)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "impl State { fn apply(&self) { one() } fn other(&self) {} }";

    const FILES: [(&str, &str); 3] = [
        ("src/a.rs", CODE),
        ("specs/m.qnt", "module m { import e.* from \"./e\" }"),
        ("specs/e.qnt", "module e { val a = 1 }"),
    ];

    fn read<'a>(changes: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |file| {
            let mut files = changes.iter().chain(&FILES);
            files
                .find(|(name, _)| *name == file)
                .map(|it| it.1.to_owned())
        }
    }

    fn never_approved() -> Spec {
        let manifest = r#"{
            "spec": "./m.qnt",
            "extraSpecs": ["./e.qnt"],
            "targets": [{ "file": "src/a.rs", "symbols": ["State::apply"] }]
        }"#;
        Spec::parse("m", manifest).unwrap()
    }

    fn approved() -> Spec {
        let mut spec = never_approved();
        let current = fingerprints(&spec, &read(&[])).ok().unwrap();
        spec.manifest.set("approval", approval(current));
        spec
    }

    fn drift(changes: &[(&str, &str)]) -> Vec<String> {
        find_drift(&approved(), &read(changes))
    }

    #[test]
    fn what_doesnt_change_the_code_or_the_model_is_no_drift() {
        assert!(drift(&[]).is_empty());
        let commented = "impl State {\n  /// Doc.\n  fn apply(&self) {\n    one()\n  }\n  \
                         fn other(&self) { x() }\n}";
        assert!(drift(&[("src/a.rs", commented)]).is_empty());
        let commented = "module e {\n  // a\n  val a = 1\n}";
        assert!(drift(&[("specs/e.qnt", commented)]).is_empty());
    }

    #[test]
    fn changed_code_and_a_changed_imported_model_are_drift() {
        assert_eq!(
            drift(&[("src/a.rs", &CODE.replace("one()", "two()"))]),
            ["code changed since the approval: src/a.rs#State::apply"]
        );
        let model = drift(&[("specs/e.qnt", "module e { val a = 2 }")]);
        assert!(model[0].starts_with("model changed"), "{model:?}");
        assert_eq!(find_drift(&never_approved(), &read(&[])).len(), 2);
    }

    #[test]
    fn a_target_or_an_import_that_isnt_covered_is_an_error() {
        assert_eq!(
            drift(&[("src/a.rs", &CODE.replace("apply", "applied"))]),
            ["missing target symbol: src/a.rs#State::apply"]
        );
        let mut spec = approved();
        spec.extra_specs.clear();
        let drift = find_drift(&spec, &read(&[]));
        assert!(
            drift[0].contains("imports specs/e.qnt: add it to extraSpecs"),
            "{drift:?}"
        );
    }

    #[test]
    fn a_manifest_says_how_its_model_is_verified() {
        let how = |verify: &str| {
            let manifest = format!(r#"{{ "verify": {verify} }}"#);
            verification(&Json::parse(&manifest).unwrap())
        };
        assert_eq!(how(r#"{ "maxSteps": 3 }"#).unwrap(), ["--max-steps=3"]);
        assert_eq!(
            how(r#"{ "backend": "tlc", "init": "initSmall", "step": "stepSmall" }"#).unwrap(),
            ["--backend=tlc", "--init=initSmall", "--step=stepSmall"]
        );
        // Neither may turn into the other check, or into none.
        assert!(how(r#"{ "backend": "tlc", "maxSteps": 3 }"#).is_err());
        assert!(how(r#"{ "backend": "tcl", "maxSteps": 3 }"#).is_err());
    }

    #[test]
    fn escaped_quotes_in_quint_strings_dont_make_a_comment_of_text() {
        assert_eq!(
            normalize_quint("val s = \"a \\\"// not a comment\\\"\" // real comment\nval b = 1"),
            "val s = \"a \\\"// not a comment\\\"\" val b = 1"
        );
    }
}
