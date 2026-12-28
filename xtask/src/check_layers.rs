//! Checks the Rust crates' dependencies, purity and module layers against `layers.rs`.

use crate::layers::{RULES, Rules};
use crate::repo::{self, basename, dirname, join};
use crate::rust_symbols::{
    PathUse, is_word, module_declarations, paths_in, production_tokens, quoted, tokenize,
    without_tests,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

/// The crates' `Cargo.toml` and `.rs` files, by path.
type Files = BTreeMap<String, String>;

/// Importing module, imported module, file, and the line of its first import.
type Edges<'a> = BTreeMap<&'a str, BTreeMap<&'a str, BTreeMap<&'a str, usize>>>;

type CrateEdges<'a> = Vec<(&'static str, Edges<'a>)>;

pub fn run(root: &Path, print_edges: bool) -> crate::Outcome {
    let files = read_crates(root, RULES.layers.iter().map(|(krate, _)| *krate))?;
    let (problems, edges) = check_layers(&files, &RULES)?;
    if print_edges {
        for (krate, from) in edges {
            println!("{krate}");
            for (module, to) in from {
                let to: Vec<&str> = to.into_keys().collect();
                println!("  {module} -> {}", to.join(", "));
            }
        }
    }
    for problem in &problems {
        eprintln!("check-layers: {problem}");
    }
    if problems.is_empty() {
        println!("check-layers: OK");
    }
    Ok(problems.is_empty())
}

fn read_crates<'a>(root: &Path, crates: impl Iterator<Item = &'a str>) -> Result<Files, String> {
    let mut files = Files::new();
    for krate in crates {
        let manifest = format!("{krate}/Cargo.toml");
        files.insert(manifest.clone(), repo::read(root, &manifest)?);
        let mut directories = vec![format!("{krate}/src")];
        while let Some(directory) = directories.pop() {
            let failed = |error| format!("{directory}: {error}");
            for entry in std::fs::read_dir(root.join(&directory)).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                let path = format!("{directory}/{}", entry.file_name().to_string_lossy());
                if entry.file_type().map_err(failed)?.is_dir() {
                    directories.push(path);
                } else if path.ends_with(".rs") {
                    let source = repo::read(root, &path)?;
                    files.insert(path, source);
                }
            }
        }
    }
    Ok(files)
}

/// A line of TOML without its comment, and that with every string emptied.
fn toml_code(line: &str) -> (String, String) {
    let (mut code, mut bare) = (String::new(), String::new());
    let mut rest = line;
    while let Some(first) = rest.chars().next() {
        let string = match first {
            '#' => break,
            '"' => quoted(rest),
            '\'' => rest[1..].find('\'').map(|end| end + 2),
            _ => None,
        };
        let length = string.unwrap_or(first.len_utf8());
        code.push_str(&rest[..length]);
        bare.push_str(if string.is_some() {
            "\"\""
        } else {
            &rest[..length]
        });
        rest = &rest[length..];
    }
    (code, bare)
}

/// The name at the start of `text`, in quotes or not, and what follows it.
fn toml_name(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let text = text.strip_prefix(['"', '\'']).unwrap_or(text);
    let end = text.find(|it| !is_word(it) && it != '-');
    let (name, rest) = text.split_at(end.unwrap_or(text.len()));
    let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest);
    (!name.is_empty()).then_some((name, rest))
}

/// What follows `dependencies` in the name of a table of them: nothing, or `.` and one crate.
fn dependency_table(section: &str) -> Option<&str> {
    section
        .match_indices("dependencies")
        .find_map(|(at, word)| {
            let before = &section[..at];
            let before = before
                .strip_suffix("dev-")
                .or_else(|| before.strip_suffix("build-"))
                .unwrap_or(before);
            let rest = &section[at + word.len()..];
            let is_whole = before.is_empty() || before.ends_with('.');
            (is_whole && (rest.is_empty() || rest.starts_with('.'))).then_some(rest)
        })
}

/// The value of `package = "..."`, which a renamed dependency has.
fn package_name(code: &str) -> Option<&str> {
    code.match_indices("package").find_map(|(at, word)| {
        if code[..at].ends_with(|it| is_word(it) || it == '-') {
            return None;
        }
        let value = code[at + word.len()..].trim_start().strip_prefix('=')?;
        let value = value.trim_start();
        value
            .starts_with(['"', '\''])
            .then(|| toml_name(value))?
            .map(|it| it.0)
    })
}

/// The crates a `Cargo.toml` depends on, by their real names, with the line of each.
fn cargo_dependencies(toml: &str) -> Vec<(String, usize)> {
    let mut found: Vec<(String, usize)> = Vec::new();
    let mut table = None;
    let mut depth = 0;
    for (index, line) in toml.lines().enumerate() {
        let line_number = index + 1;
        let (code, bare) = toml_code(line);
        let header = code
            .trim()
            .strip_prefix('[')
            .and_then(|it| it.strip_suffix(']'));
        if let Some(section) = header.filter(|_| depth == 0) {
            table = dependency_table(section.trim()).map(str::to_owned);
            let own = table.as_deref().and_then(|it| it.strip_prefix('.'));
            if let Some((name, "")) = own.and_then(toml_name) {
                found.push((name.to_owned(), line_number));
            }
            continue;
        }
        if let Some(rest) = &table {
            if let Some((name, value)) = toml_name(&code)
                && depth == 0
                && rest.is_empty()
                && value.trim_start().starts_with(['.', '='])
            {
                found.push((name.to_owned(), line_number));
            }
            if let (Some(name), Some(last)) = (package_name(&code), found.last_mut()) {
                last.0 = name.to_owned();
            }
        }
        depth += bare.matches(['[', '{']).count();
        depth = depth.saturating_sub(bare.matches([']', '}']).count());
    }
    for (name, _) in &mut found {
        *name = name.replace('_', "-");
    }
    found
}

/// Whether a path names `forbidden` or something in it, or brings it in with a glob.
fn names(segments: &[&str], forbidden: &str) -> bool {
    let forbidden: Vec<&str> = forbidden.split("::").collect();
    match segments {
        _ if segments.starts_with(&forbidden) => true,
        [outer @ .., "*"] => forbidden.starts_with(outer),
        _ => false,
    }
}

/// A source file as the compiler sees it.
struct Place<'a> {
    /// What it hangs from: `lib` or `main`.
    root: &'static str,
    /// Its module path there.
    module: Vec<&'a str>,
    /// The modules it has in other files.
    children: HashSet<&'a str>,
}

impl<'a> Place<'a> {
    fn top(&self) -> &'a str {
        self.module.first().copied().unwrap_or(self.root)
    }
}

type Tree<'a> = BTreeMap<&'a str, Place<'a>>;

/// Each source file of a crate that a `mod` leads to.
fn module_tree<'a>(src: &str, files: &'a Files) -> Result<Tree<'a>, String> {
    let mut tree = Tree::new();
    for root in ["lib", "main"] {
        if let Some((file, _)) = files.get_key_value(&format!("{src}/{root}.rs")) {
            visit(file, root, Vec::new(), src, files, &mut tree)?;
        }
    }
    Ok(tree)
}

fn visit<'a>(
    file: &'a str,
    root: &'static str,
    module: Vec<&'a str>,
    child_directory: &str,
    files: &'a Files,
    tree: &mut Tree<'a>,
) -> Result<(), String> {
    let tokens = tokenize(&files[file]).map_err(|error| format!("{file}: {error}"))?;
    let declared = module_declarations(&without_tests(&tokens));
    let place = Place {
        root,
        module: module.clone(),
        children: declared.iter().map(|it| it.name).collect(),
    };
    tree.insert(file, place);
    for declaration in declared {
        let name = declaration.name;
        let own = join(child_directory, name);
        let candidates: Vec<(String, String)> = if declaration.files.is_empty() {
            vec![
                (format!("{own}.rs"), own.clone()),
                (format!("{own}/mod.rs"), own),
            ]
        } else {
            let named = declaration.files.iter();
            named
                .map(|it| join(dirname(file), it))
                .map(|child| (child.clone(), dirname(&child).to_owned()))
                .collect()
        };
        for (child, directory) in candidates {
            if let Some((child, _)) = files.get_key_value(&child)
                && !tree.contains_key(child.as_str())
            {
                let module = [&module[..], &[name]].concat();
                visit(child, root, module, &directory, files, tree)?;
            }
        }
    }
    Ok(())
}

/// The top-level module of the crate that a path leads to, or `None` for one outside it.
fn module_of<'a>(
    used: &PathUse<'a>,
    place: &Place<'a>,
    roots: &BTreeMap<&str, &Place<'a>>,
    library_name: &str,
) -> Option<&'a str> {
    let first = used.segments[0];
    let mut root = place.root;
    let target = if first == "crate" {
        used.segments[1..].to_vec()
    } else if first == "self" || first == "super" {
        let mut target = [&place.module[..], &used.module[..]].concat();
        let mut rest = &used.segments[..];
        while let ["self" | "super", after @ ..] = rest {
            if rest[0] == "super" {
                target.pop();
            }
            rest = after;
        }
        target.extend(rest);
        target
    } else if used.module.is_empty() && place.children.contains(first) {
        [&place.module[..], &used.segments[..]].concat()
    } else if first == library_name && root == "main" {
        root = "lib";
        used.segments[1..].to_vec()
    } else {
        return None;
    };
    let top = target.first().copied();
    let is_module = |it: &&str| {
        roots
            .get(root)
            .is_some_and(|root| root.children.contains(it))
    };
    Some(top.filter(is_module).unwrap_or(root))
}

/// Groups of modules that import each other, directly or around.
fn cycles<'a>(edges: &Edges<'a>) -> BTreeSet<Vec<&'a str>> {
    let mut reach: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (&start, targets) in edges {
        let mut seen = BTreeSet::new();
        let mut todo: Vec<&str> = targets.keys().copied().collect();
        while let Some(next) = todo.pop() {
            if seen.insert(next) {
                todo.extend(edges.get(next).into_iter().flat_map(BTreeMap::keys));
            }
        }
        reach.insert(start, seen);
    }
    let leads = |from: &str, to: &str| reach.get(from).is_some_and(|it| it.contains(to));
    let in_cycle = reach.iter().filter(|(module, _)| leads(module, module));
    in_cycle
        .map(|(module, seen)| {
            seen.iter()
                .copied()
                .filter(|it| leads(it, module))
                .collect()
        })
        .collect()
}

/// What `table` has for `key`, or nothing.
fn of<T: Copy + Default>(table: &[(&str, T)], key: &str) -> T {
    let found = table.iter().find(|(name, _)| *name == key);
    found.map(|it| it.1).unwrap_or_default()
}

fn check_modules<'a>(
    krate: &str,
    files: &'a Files,
    rules: &Rules,
    problems: &mut Vec<String>,
) -> Result<Edges<'a>, String> {
    let src = format!("{krate}/src");
    let tree = module_tree(&src, files)?;
    let is_root = |place: &&Place| place.module.is_empty();
    let roots: BTreeMap<&str, &Place> = tree
        .values()
        .filter(is_root)
        .map(|it| (it.root, it))
        .collect();
    let library_name = basename(krate).replace('-', "_");

    let mut layer_of: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, (_, modules)) in of(rules.layers, krate).iter().enumerate() {
        for module in *modules {
            if layer_of.insert(module, index).is_some() {
                problems.push(format!("{krate}: `{module}` is in two layers of `layers`"));
            }
        }
    }
    let modules: BTreeSet<&str> = tree.values().map(Place::top).collect();
    // `a/tests.rs` holds the tests of `a.rs`, which are no part of the crate as others see it.
    let is_tests = |file: &str| {
        let tested = file.strip_suffix("/tests.rs").map(|it| format!("{it}.rs"));
        let tested = tested.filter(|it| tree.contains_key(it.as_str()));
        tested.is_some_and(|it| files[&it].contains("#[cfg(test)]\nmod tests;"))
    };
    for file in files.keys() {
        let in_src = file.strip_prefix(&src).and_then(|it| it.strip_prefix('/'));
        if in_src.is_some_and(|it| !it.starts_with("bin/"))
            && !tree.contains_key(file.as_str())
            && !is_tests(file)
        {
            problems.push(format!(
                "{file}: no `mod` leads here from lib.rs or main.rs"
            ));
        }
    }
    for module in &modules {
        if !layer_of.contains_key(module) {
            problems.push(format!(
                "{krate}: `{module}` has no layer; add it to `layers`"
            ));
        }
    }
    for module in layer_of.keys() {
        if !modules.contains(module) {
            problems.push(format!(
                "{krate}: `layers` names `{module}`, which is gone; remove it"
            ));
        }
    }

    let mut edges: Edges = modules.iter().map(|it| (*it, BTreeMap::new())).collect();
    for (file, place) in &tree {
        let from = place.top();
        for used in paths_of(file, files)? {
            let to = module_of(&used, place, &roots, &library_name);
            if let Some(to) = to.filter(|to| *to != from) {
                let targets = edges.entry(from).or_default().entry(to).or_default();
                targets.entry(file).or_insert(used.line);
            }
        }
    }

    let allowed = of(rules.allowed_upward_imports, krate);
    let mut upward = BTreeSet::new();
    for (from, targets) in &edges {
        for (to, places) in targets {
            match (layer_of.get(from), layer_of.get(to)) {
                (Some(own), Some(other)) if own > other => {}
                _ => continue,
            }
            let edge = format!("{from} -> {to}");
            for (file, line) in places {
                upward.insert((edge.clone(), *file));
                if !of(allowed, &edge).contains(file) {
                    problems.push(format!(
                        "{file}:{line}: `{from}` may not import `{to}`, which is in a higher layer"
                    ));
                }
            }
        }
    }
    for (edge, places) in allowed {
        for file in *places {
            if !upward.contains(&((*edge).to_owned(), *file)) {
                problems.push(format!(
                    "{krate}: `allowed_upward_imports` lists \"{edge}\" in {file}, which is gone; \
                     remove it"
                ));
            }
        }
    }

    let known = of(rules.allowed_cycle_members, krate);
    let groups = cycles(&edges);
    for group in &groups {
        let added: Vec<&str> = group
            .iter()
            .copied()
            .filter(|it| !known.contains(it))
            .collect();
        if !added.is_empty() {
            problems.push(format!(
                "{krate}: `{}` joined an import cycle: {}",
                added.join("`, `"),
                group.join(" <-> ")
            ));
        }
    }
    for module in known {
        if !groups.iter().flatten().any(|it| it == module) {
            problems.push(format!(
                "{krate}: `allowed_cycle_members` lists `{module}`, which is in no cycle; remove it"
            ));
        }
    }
    Ok(edges)
}

fn paths_of<'a>(file: &str, files: &'a Files) -> Result<Vec<PathUse<'a>>, String> {
    let tokens = production_tokens(&files[file]).map_err(|error| format!("{file}: {error}"))?;
    Ok(paths_in(&tokens))
}

/// Every broken rule, and each crate's module graph.
fn check_layers<'a>(
    files: &'a Files,
    rules: &Rules,
) -> Result<(Vec<String>, CrateEdges<'a>), String> {
    let mut problems = Vec::new();

    for (krate, forbidden) in rules.forbidden_dependencies {
        let manifest = format!("{krate}/Cargo.toml");
        let toml = files
            .get(&manifest)
            .ok_or_else(|| format!("no {manifest}"))?;
        for (name, line) in cargo_dependencies(toml) {
            if forbidden.contains(&name.as_str()) {
                problems.push(format!("{manifest}:{line}: may not depend on `{name}`"));
            }
        }
    }

    for file in rules.pure_files {
        if !files.contains_key(*file) {
            problems.push(format!(
                "`pure_files` names {file}, which is gone; update xtask/src/layers.rs"
            ));
            continue;
        }
        for used in paths_of(file, files)? {
            if let Some(impure) = rules
                .impure_paths
                .iter()
                .find(|it| names(&used.segments, it))
            {
                let line = used.line;
                problems.push(format!(
                    "{file}:{line}: does no I/O, so it may not use `{impure}`"
                ));
            }
        }
    }

    let (harnesses, platform) = (rules.harnesses, rules.platform);
    let harness_source = format!("{}/src/", harnesses.krate);
    let platform_source = format!("{}/src/", platform.krate);
    for (file, source) in files {
        let in_harnesses = file.strip_prefix(&harness_source);
        if in_harnesses.is_some_and(|it| !harnesses.registered_in.contains(&it)) {
            let own = basename(file).trim_end_matches(".rs");
            let tokens = tokenize(source).map_err(|error| format!("{file}: {error}"))?;
            let declared = module_declarations(&tokens).into_iter();
            let declared = declared.map(|it| (vec![it.name], 1));
            let used = paths_of(file, files)?
                .into_iter()
                .map(|it| (it.segments, it.line));
            for (segments, line) in used.chain(declared) {
                let mut others = harnesses.modules.iter().filter(|it| **it != own);
                if let Some(harness) = others.find(|it| segments.contains(it)) {
                    let registry = harnesses.registered_in.join(" and ");
                    problems.push(format!(
                        "{file}:{line}: only {registry} may name `{harness}`"
                    ));
                }
            }
        }
        let in_platform = file.strip_prefix(&platform_source);
        if in_platform.is_some_and(|it| !it.starts_with(platform.directory)) {
            let only_there: Vec<&str> = platform.only_there.split("::").collect();
            for used in paths_of(file, files)? {
                if used.segments.ends_with(&only_there) {
                    problems.push(format!(
                        "{file}:{}: use `{}`, not `{}`",
                        used.line, platform.instead, platform.only_there
                    ));
                }
            }
        }
    }

    let mut edges = Vec::new();
    for (krate, _) in rules.layers {
        edges.push((*krate, check_modules(krate, files, rules, &mut problems)?));
    }
    let mut seen = HashSet::new();
    problems.retain(|it| seen.insert(it.clone()));
    Ok((problems, edges))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{Harnesses, Platform};

    const TEST_RULES: Rules = Rules {
        forbidden_dependencies: &[("crates/engine", &["tokio"])],
        pure_files: &["crates/engine/src/core.rs"],
        impure_paths: &["std::fs", "tokio"],
        harnesses: Harnesses {
            krate: "crates/engine",
            modules: &["claude", "codex"],
            registered_in: &["lib.rs"],
        },
        platform: Platform {
            krate: "crates/engine",
            directory: "platform/",
            only_there: "fs::rename",
            instead: "platform::rename",
        },
        layers: &[(
            "crates/engine",
            &[
                ("top", &["lib"]),
                ("middle", &["core", "claude", "codex"]),
                ("bottom", &["platform"]),
            ],
        )],
        allowed_upward_imports: &[],
        allowed_cycle_members: &[],
    };

    const LIB: &str = "mod claude;\nmod codex;\nmod core;\nmod platform;\nuse core::Core;";

    const CLEAN: [(&str, &str); 7] = [
        (
            "Cargo.toml",
            "[dependencies]\nserde = { version = \"1\", features = [\n  \"derive\",\n] }\n",
        ),
        ("src/lib.rs", LIB),
        ("src/claude.rs", ""),
        ("src/codex.rs", ""),
        (
            "src/core.rs",
            "use crate::platform::rename;\n#[cfg(test)]\nmod tests { use std::fs; }",
        ),
        (
            "src/platform/mod.rs",
            "mod unix;\npub fn rename() { std::fs::rename(a, b) }",
        ),
        ("src/platform/unix.rs", "use super::rename;"),
    ];

    fn problems_under(rules: &Rules, changes: &[(&str, &str)]) -> String {
        let files = CLEAN.iter().chain(changes);
        let files = files.map(|(file, text)| (format!("crates/engine/{file}"), (*text).to_owned()));
        check_layers(&files.collect(), rules).unwrap().0.join("\n")
    }

    fn problems(changes: &[(&str, &str)]) -> String {
        problems_under(&TEST_RULES, changes)
    }

    #[track_caller]
    fn assert_has(problems: &str, expected: &str) {
        assert!(
            problems.contains(expected),
            "no {expected:?} in {problems:?}"
        );
    }

    #[test]
    fn a_crate_that_keeps_the_rules_passes() {
        assert_eq!(problems(&[]), "");
    }

    #[test]
    fn dependencies_are_read_from_every_kind_of_table_by_their_real_name() {
        let manifest = r#"
[package]
name = "a" # [dependencies]
[dependencies]
one = { version = "1", features = [
    "x", # tokio = 1
] }
two.workspace = true
alias = { package = "three", version = "1" } # package = "tokio"
my-package = "1.0"
# package = "tokio"
[target.'cfg(unix)'.dev-dependencies]
four_b = "1"
[build-dependencies.five]
version = "1"
[features]
six = []"#;
        let found = cargo_dependencies(manifest);
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            ["one", "two", "three", "my-package", "four-b", "five"]
        );
        assert_has(
            &problems(&[("Cargo.toml", "[dev-dependencies]\ntokio = \"1\"")]),
            "not depend on `tokio`",
        );
    }

    #[test]
    fn a_pure_file_may_not_reach_the_system() {
        for source in [
            "use std::{fs, io};",
            "use std::fs as f;",
            "fn a() { std::fs::read(p) }",
            "use std::*;",
        ] {
            assert_has(
                &problems(&[("src/core.rs", source)]),
                "core.rs:1: does no I/O, so it may not use `std::fs`",
            );
        }
    }

    #[test]
    fn only_the_registry_names_a_clis_module() {
        assert_has(
            &problems(&[("src/claude.rs", "use super::codex::X;")]),
            "only lib.rs may name `codex`",
        );
        assert_has(
            &problems(&[("src/core.rs", "use crate::{claude::A};")]),
            "only lib.rs may name `claude`",
        );
    }

    #[test]
    fn a_rename_outside_platform_is_found_under_any_name() {
        for source in [
            "use std::fs::rename;",
            "use std::fs as f; fn a() { f::rename(b, c) }",
        ] {
            assert_has(
                &problems(&[("src/codex.rs", source)]),
                "use `platform::rename`",
            );
        }
    }

    #[test]
    fn every_module_has_a_layer_and_is_compiled() {
        let with_extra = format!("{LIB} mod extra;");
        assert_has(
            &problems(&[("src/lib.rs", &with_extra), ("src/extra.rs", "")]),
            "`extra` has no layer",
        );
        assert_has(&problems(&[("src/orphan.rs", "")]), "no `mod` leads here");
        let tests = ("src/codex/tests.rs", "use std::fs;");
        assert_has(&problems(&[tests]), "no `mod` leads here");
        let codex = ("src/codex.rs", "#[cfg(test)]\nmod tests;");
        assert_eq!(problems(&[codex, tests]), "");
    }

    #[test]
    fn upward_imports_and_cycles_fail_unless_listed_and_a_stale_listing_fails() {
        let upward = [("src/platform/unix.rs", "use crate::core::Core;")];
        assert_has(&problems(&upward), "`platform` may not import `core`");
        assert_has(
            &problems(&upward),
            "joined an import cycle: core <-> platform",
        );

        let allowed = Rules {
            allowed_upward_imports: &[(
                "crates/engine",
                &[("platform -> core", &["crates/engine/src/platform/unix.rs"])],
            )],
            allowed_cycle_members: &[("crates/engine", &["core", "platform"])],
            ..TEST_RULES
        };
        assert_eq!(problems_under(&allowed, &upward), "");
        let stale = problems_under(&allowed, &[]);
        assert_has(
            &stale,
            "`allowed_upward_imports` lists \"platform -> core\"",
        );
        assert_has(&stale, "`allowed_cycle_members` lists `core`");
    }
}
