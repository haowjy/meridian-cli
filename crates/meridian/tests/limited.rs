//! What an agent that is held to a sandbox can't do through Meridian: decide how something is run, or what it is told. A session of
//! Python Meridian's stands for one here, and in `live_limited.rs` it is a real one.

#[allow(dead_code, reason = "these tests need little of it")]
#[path = "support/home.rs"]
mod home;
#[cfg(unix)]
#[path = "support/person.rs"]
mod person;
#[path = "support/spawning.rs"]
mod spawning;

use home::Home;
use meridian::ShimLock;
use meridian::daemon::state::Recipe;
use meridian::limits::Sandbox;
use meridian::wire::Status;
#[cfg(unix)]
use person::Person;
use serde_json::{Value, json};
use spawning::AGENT;
#[cfg(unix)]
use spawning::ShimByHand;
#[cfg(unix)]
use std::ffi::OsStr;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

impl Home {
    fn starts(&self, handle: &str) -> Vec<Value> {
        let journal = std::fs::read_to_string(self.journal(handle)).unwrap();
        let lines = journal.lines().map(|it| serde_json::from_str(it).unwrap());
        let facts = lines.flat_map(|it: Value| it["facts"].as_array().unwrap().clone());
        facts.filter(|it| it["type"] == "process.started").collect()
    }

    /// The sandbox of each of its processes, and whether it could start spawns.
    fn held(&self, handle: &str) -> Vec<(Sandbox, bool)> {
        let recipes = self.starts(handle).into_iter().map(|mut it| {
            let recipe: Recipe = serde_json::from_value(it["recipe"].take()).unwrap();
            recipe.limits()
        });
        recipes.map(|it| (it.sandbox(), it.may_spawn)).collect()
    }
}

#[test]
fn it_names_neither_a_program_nor_an_argument() {
    let home = Home::new();
    let start = ["spawn", "--bg", "--harness", "fake", "--prompt", "one"];
    home.run(&[&start[..], &["--program", AGENT]].concat());
    home.end("p1");
    let again = ["spawn", "--bg", "--continue", "p1", "--prompt", "two"];
    for command in [&start[..], &again] {
        for how in [["--program", AGENT], ["--arg", "--anything"]] {
            let answer = home.as_limited(&[command, &how].concat(), &[]);
            assert!(answer.contains("no program and no arguments"), "{answer}");
        }
    }
    assert_eq!(home.every_thread().len(), 1);
    let journal = std::fs::read_to_string(home.journal("p1")).unwrap();
    assert_eq!(journal.matches("process.started").count(), 1);
}

/// A person with a stand-in for Codex, which leaves in `seen` what of its environment these tests ask for. It holds nothing: whether
/// the real one does is for `live_limited.rs`.
#[cfg(unix)]
struct WithCodex {
    person: Person,
    seen: PathBuf,
}

#[cfg(unix)]
impl WithCodex {
    fn new() -> Self {
        let mut person = Person::new();
        let seen = person.directory.join("seen");
        person.log_in_with(&[]);
        let script = format!(
            "[ \"$1\" = --version ] && {{ echo codex-cli 0.180.0; exit; }}\n\
             for it; do case $it in shell_environment_policy.set.TMPDIR=*) given=${{it#*=}};; esac; done\n\
             echo \"[$OWN] $given\" >> '{}'\n\
             while [ -e '{}/wait' ]; do sleep 0.02; done\n\
             exec '{AGENT}' \"$@\"",
            seen.display(),
            person.directory.display()
        );
        person.install("codex", &script);
        person.home.define_agent(person.home.work.path(), "Help.");
        person.start_daemon();
        Self { person, seen }
    }

    /// What the profile of its agents allows.
    fn allow(&self, policy: &serde_json::Value) {
        let file = self.person.home.work.path().join("policy.json");
        std::fs::write(file, policy.to_string()).unwrap();
    }

    fn by_owner(&self, args: &[&str]) -> (bool, String) {
        let mut command = self.person.command(args);
        command.env("OWN", "of the owner");
        person::said(command)
    }

    /// Its environment has programs of its own.
    fn by_limited(&self, args: &[&str]) -> String {
        let own = self.person.directory.with_file_name("own");
        let path = format!("{}:{}", own.display(), std::env::var("PATH").unwrap());
        let its = [
            ("OWN", OsStr::new("of the limited")),
            ("PATH", OsStr::new(&path)),
        ];
        self.person.home.as_limited(args, &its)
    }

    fn starts(&self, handle: &str) -> Vec<Value> {
        self.person.home.starts(handle)
    }

    /// The policy of its newest process, which is the one of this number, once that has ended.
    #[track_caller]
    fn policy(&self, handle: &str, number: usize) -> Value {
        let home = &self.person.home;
        home.wait_until(handle, |it| it.ended && self.starts(handle).len() == number);
        let state = home.show(handle);
        assert_eq!(state.status, Status::Ok, "{handle}: {state:?}");
        let confinement = self.starts(handle).pop().unwrap()["confinement"].take();
        assert_eq!(
            confinement["policy"]["approvals"], "deny",
            "{handle}: {confinement}"
        );
        confinement
    }

    fn seen(&self) -> Vec<String> {
        let seen = std::fs::read_to_string(&self.seen).unwrap_or_default();
        seen.lines().map(str::to_owned).collect()
    }
}

#[cfg(unix)]
const HELPER: [&str; 7] = [
    "spawn",
    "--agent",
    "helper",
    "--harness",
    "codex",
    "--prompt",
    "one",
];

/// New, continued, forked, woken by a message or by a held one, with other instructions, and by another daemon than began it:
/// each has a policy, and neither its environment nor its Mars is of the limited agent that asks.
#[cfg(unix)]
#[test]
fn nothing_starts_for_a_limited_agent_but_under_a_policy_and_in_its_users_environment() {
    for is_limited in [true, false] {
        let mut its = WithCodex::new();
        let home = its.person.home.work.path().to_owned();
        std::fs::write(home.join("meridian.toml"), "[idle]\nttl_seconds = 1\n").unwrap();
        // For what whoever starts something doesn't set.
        let local = "[env]\nOWN = 'of the local file'\n";
        std::fs::write(home.join("meridian.local.toml"), local).unwrap();
        let ran = its.person.around.path().join("ran");
        for name in ["codex", "mars", "sh"] {
            let own = format!("touch '{}'", ran.display());
            its.person.install(&format!("../../own/{name}"), &own);
        }
        // An owner's agent is held by its profile alone.
        if !is_limited {
            its.allow(&json!({ "sandbox": "workspace-write" }));
        }
        let ask = |its: &WithCodex, args: &[&str]| {
            let said = match is_limited {
                true => its.by_limited(args),
                false => its.by_owner(args).1,
            };
            println!("{args:?}: {said}");
            said
        };
        let mut starts = 0;
        let mut started = |its: &WithCodex, handle: &str, number: usize| {
            let confinement = its.policy(handle, number);
            let must_hold = confinement["must_hold"].as_array().unwrap();
            assert_eq!(!must_hold.is_empty(), is_limited);
            starts += 1;
            let seen = its.seen();
            assert_eq!(seen.len(), starts, "{seen:?}");
            let whose = if is_limited {
                "[of the local file] "
            } else {
                "[of the owner] "
            };
            let directory = seen[starts - 1].strip_prefix(whose);
            let directory: PathBuf =
                serde_json::from_str(directory.expect(&seen[starts - 1])).unwrap();
            assert!(directory.to_str().unwrap().contains("/tmp/mn"), "{seen:?}");
            assert!(!directory.exists(), "{directory:?} is left");
        };
        let again = |how, handle, words| ["spawn", how, handle, "--prompt", words];
        let said = ask(&its, &HELPER);
        assert!(said.contains("Help."), "{said}");
        started(&its, "p1", 1);
        ask(&its, &again("--continue", "p1", "two"));
        started(&its, "p1", 2);
        ask(&its, &again("--fork", "p1", "three"));
        started(&its, "p2", 1);
        ask(&its, &["message", "p1", "four", "--wake"]);
        started(&its, "p1", 3);
        std::thread::sleep(Duration::from_millis(1100));
        let held = ask(&its, &["message", "p1", "five"]);
        assert!(held.contains("h1"), "{held}");
        ask(&its, &["message", "p1", "--wake", "--held", "h1"]);
        started(&its, "p1", 4);
        its.person.home.define_agent(&home, "Help better.");
        its.person.run(&["config", "reload", "--force"]);
        ask(&its, &["message", "p1", "six", "--wake"]);
        started(&its, "p1", 5);
        its.person.kill_daemon();
        its.person.start_daemon();
        ask(&its, &["message", "p1", "seven", "--wake"]);
        started(&its, "p1", 6);
        assert!(!ran.exists(), "a program of the limited agent ran");
    }
}

#[cfg(unix)]
impl WithCodex {
    /// Whatever starts from now on stands still once it runs, and what stands still goes on.
    fn stand_still(&self, does: bool) {
        let wait = self.person.directory.join("wait");
        match does {
            true => std::fs::write(wait, "").unwrap(),
            false => std::fs::remove_file(wait).unwrap(),
        }
    }

    /// Returns its handle once its CLI runs.
    fn begin(&self, more: &[&str]) -> String {
        let before = self.seen().len();
        let (done, said) = self.by_owner(&[&HELPER[..], &["--bg", "--json"], more].concat());
        assert!(done, "{said}");
        let limit = Instant::now() + home::LIMIT;
        while self.seen().len() == before {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(20));
        }
        let accepted: Value = serde_json::from_str(said.lines().next().unwrap()).unwrap();
        accepted["handle"].as_str().unwrap().to_owned()
    }
}

#[cfg(unix)]
#[test]
fn what_no_cli_can_be_held_to_is_refused_by_name() {
    let its = WithCodex::new();
    let agy = format!("[ \"$1\" = --version ] && {{ echo 1.6.5; exit; }}\nexec '{AGENT}' \"$@\"");
    its.person.install("agy", &agy);
    its.allow(&json!({ "sandbox": "workspace-write" }));
    // Antigravity's server would run outside of it, and more.
    let start = ["spawn", "--harness", "agy", "--prompt", "one"];
    let refused = its.by_limited(&start);
    assert!(
        refused.contains("agy can't be held to this agent's limits"),
        "{refused}"
    );
    let refused = its.by_limited(&["spawn", "--harness", "fake", "--prompt", "one"]);
    assert!(refused.contains("fake"), "{refused}");
    let (_, refused) = its.by_owner(&[&HELPER[..], &["--arg", "--search"]].concat());
    assert!(refused.contains("(--arg) could undo that"), "{refused}");
    let (_, refused) = its.by_owner(&[
        "--harness",
        "claude",
        "--program",
        AGENT,
        "--agent",
        "helper",
    ]);
    assert!(
        refused.contains("a chat can't be held to the \"workspace-write\" sandbox"),
        "{refused}"
    );
    assert!(its.person.home.every_thread().is_empty());
    // Not even its instructions, or what a chat's CLI would load.
    for left in [
        its.person.home.project().join("inputs"),
        its.person.home.root.path().join("clients"),
    ] {
        assert!(!left.exists(), "{left:?}");
    }

    // Its owner decides, and hears what it isn't held to.
    let start = [&start[..], &["--agent", "helper", "--json"]].concat();
    let (_, said) = its.by_owner(&start);
    assert!(
        said.contains("Antigravity") || said.contains("agy"),
        "{said}"
    );
    let started = its.starts("p1").pop().expect(&said);
    assert_eq!(started["confinement"]["must_hold"], json!([]), "{started}");
}

/// Which hosts a profile names, also of an agent that a limited one starts, and what a project's own files would open.
#[cfg(unix)]
#[test]
fn a_policy_has_the_network_and_the_places_of_the_profile_alone() {
    let its = WithCodex::new();
    let work = its.person.home.work.path().canonicalize().unwrap();
    let network = json!({ "mode": "allowlist", "allow": ["example.com", "**.example.org"], "deny": ["x.example.org"] });
    its.allow(&json!({ "sandbox": "workspace-write", "network": network }));
    let elsewhere = its
        .person
        .around
        .path()
        .canonicalize()
        .unwrap()
        .join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let opened = format!("[workspace.more]\npath = '{}'\n", elsewhere.display());
    std::fs::write(work.join("meridian.toml"), opened).unwrap();
    let (_, said) = its.by_owner(&HELPER);
    assert!(said.contains("Help."), "{said}");
    let policy = its.policy("p1", 1)["policy"].take();
    let hosts = json!({ "allow_hosts": ["example.com", "example.org", "*.example.org"], "deny_hosts": ["x.example.org"] });
    assert_eq!(policy["network"]["filtered"], hosts, "{policy}");
    let roots = policy["extra_roots"].as_array().unwrap();
    let roots = roots.iter().map(|it| it["real_path"].as_str().unwrap());
    assert!(roots.clone().count() > 0 && roots.clone().all(|it| Path::new(it).starts_with(&work)));

    // Whoever asks has no network, so what it starts has none.
    its.by_limited(&HELPER);
    let policy = its.policy("p2", 1)["policy"].take();
    assert_eq!(policy["network"], "off", "{policy}");

    // Nothing opens all but some.
    let network = json!({ "mode": "allow", "allow": [], "deny": ["x.example.org"] });
    its.allow(&json!({ "sandbox": "workspace-write", "network": network }));
    let (_, said) = its.by_owner(&HELPER);
    assert!(
        said.contains("can reach every host, also what its `network-deny` names (x.example.org)"),
        "{said}"
    );
    assert_eq!(its.policy("p3", 1)["policy"]["network"], "open");

    // In a linked worktree it commits, so it has to read the main checkout.
    let tree = elsewhere.with_file_name("tree");
    person::git(&work, &["worktree", "add", "-q", tree.to_str().unwrap()]);
    its.by_owner(&[&HELPER[..], &["--task-dir", tree.to_str().unwrap()]].concat());
    let mut roots = its.policy("p4", 1)["policy"]["extra_roots"].take();
    let roots = roots.as_array_mut().unwrap();
    let mode = |of: &Path| {
        roots
            .iter()
            .find(|it| it["real_path"] == json!(of))
            .map(|it| &it["mode"])
    };
    assert_eq!(
        (mode(&tree), mode(&work)),
        (Some(&json!("rw")), Some(&json!("ro"))),
        "{roots:?}"
    );
}

/// What it writes there itself counts for nobody, and what its user has said yes to counts for it too.
#[cfg(unix)]
#[test]
fn a_projects_variables_are_a_limited_agents_only_once_its_user_has_seen_them() {
    let its = WithCodex::new();
    let work = its.person.home.work.path();
    std::fs::write(work.join("meridian.toml"), "[env]\nOWN = 'planted'\n").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let said = its.by_limited(&HELPER);
    assert!(said.contains("`meridian-next config confirm`"), "{said}");
    assert!(!said.contains("planted"), "{said}");
    its.person.home.confirm(work, Some(true));
    its.by_limited(&HELPER);
    let seen = its.seen();
    let begins: Vec<_> = seen
        .iter()
        .map(|it| it.split(' ').next().unwrap())
        .collect();
    assert_eq!(begins, ["[]", "[planted]"]);
}

/// What it may write there is a project's ID too.
#[cfg(unix)]
#[test]
fn the_id_of_each_project_that_it_works_in_is_kept_from_before() {
    let its = WithCodex::new();
    its.allow(&json!({ "sandbox": "workspace-write" }));
    let around = its.person.around.path().canonicalize().unwrap();
    let ids = [("named", Some("aaa")), ("unnamed", None)];
    for (name, id) in ids {
        let other = around.join(name);
        std::fs::create_dir(&other).unwrap();
        let text = id.map(|id| format!("[project]\nid = '{id}'\n"));
        std::fs::write(other.join("meridian.toml"), text.unwrap_or_default()).unwrap();
        its.by_owner(&[&HELPER[..], &["--task-dir", other.to_str().unwrap()]].concat());
    }
    let kept = its.person.home.state().join("confirmed.json");
    let kept: Value = serde_json::from_slice(&std::fs::read(kept).unwrap()).unwrap();
    for (name, id) in ids {
        let known = &kept["ids"][around.join(name).to_str().unwrap()];
        assert_eq!(*known, json!(id), "{kept}");
    }
    // It was started from here, but can write nothing here.
    assert_eq!(kept["ids"].as_object().unwrap().len(), 2, "{kept}");
}

/// Whoever was started there, and what is there by then asks nothing.
#[cfg(unix)]
#[test]
fn a_project_further_in_is_kept_from_whoever_works_around_it() {
    let its = WithCodex::new();
    let work = its.person.home.work.path();
    let inner = work.join("inner");
    std::fs::create_dir(&inner).unwrap();
    for (file, text) in [
        ("agent.md", "Help."),
        ("meridian.toml", ""),
        ("mars.toml", ""),
    ] {
        std::fs::write(inner.join(file), text).unwrap();
    }
    let in_there = || {
        let mut start = its.person.command(&HELPER);
        start.current_dir(&inner);
        person::said(start)
    };
    assert!(in_there().0);
    its.allow(&json!({ "sandbox": "workspace-write" }));
    its.by_owner(&HELPER);
    let policy = its.policy("p2", 1).to_string();
    let settings = inner.canonicalize().unwrap().join(".claude");
    assert!(policy.contains(settings.to_str().unwrap()), "{policy}");
    assert!(in_there().0);
    std::fs::write(inner.join("mars.toml"), "[agents.helper]\neffort = 'low'").unwrap();
    let (started, said) = in_there();
    assert!(
        !started && said.contains("`[agents.helper] effort` in mars.toml"),
        "{said}"
    );
}

/// What Mars goes by at a launch says what an agent is held to, and an agent can write it.
#[test]
fn a_change_to_what_mars_goes_by_starts_nobody_until_its_owner_confirms_it() {
    let home = Home::new();
    let work = home.work.path();
    let write = |file: &str, text: &str| {
        std::fs::create_dir_all(work.join(file).parent().unwrap()).unwrap();
        std::fs::write(work.join(file), text).unwrap();
    };
    home.define_agent(work, "Help.");
    let settings = |version: &str, more: &str| {
        let of_a_sync = format!("[dependencies.a]\nurl = 'x'\nversion = '{version}'\n");
        write(
            "mars.toml",
            &format!("{of_a_sync}[agents.helper]\neffort = 'high'\n{more}"),
        );
    };
    let start = [
        "spawn",
        "--agent",
        "helper",
        "--harness",
        "fake",
        "--prompt",
        "one",
    ];
    let starts = || {
        let before = home.every_thread().len();
        home.run(&start);
        assert_eq!(home.every_thread().len(), before + 1);
    };
    let refused = |names: &str| {
        let refusals = [home.refusal(&start), home.as_limited(&start, &[])];
        for refusal in refusals {
            assert!(refusal.contains(names), "{refusal}");
            assert!(
                refusal.contains("`meridian-next config confirm`"),
                "{refusal}"
            );
        }
        for not_confirming in [
            home.run(&["config", "reload"]),
            home.as_limited(&["config", "reload"], &[]),
        ] {
            assert!(not_confirming.contains(names), "{not_confirming}");
        }
        home.refusal(&start);
        let confirmed = home.confirm(work, None).join(", ");
        assert!(confirmed.contains(names), "{confirmed}");
    };
    let limited = |sandbox: &str| {
        home.hold_agent(work, Some(sandbox));
        starts();
        home.hold_agent(work, None);
    };
    let asks_nothing = || {
        starts();
        let reloaded = home.run(&["config", "reload"]);
        assert!(!reloaded.contains("counts only once"), "{reloaded}");
    };
    // None that starts here could write it and do no more. One that only reads can't write it either.
    for before in [None, Some("read-only")] {
        before.map(limited);
        settings("1", "");
        asks_nothing();
        settings("1", "sandbox = 'danger-full-access'");
        asks_nothing();
        std::fs::remove_file(work.join("mars.toml")).unwrap();
        asks_nothing();
        #[cfg(unix)]
        {
            write("elsewhere", "[agents.helper]\neffort = 'low'\n");
            std::os::unix::fs::symlink("elsewhere", work.join("mars.toml")).unwrap();
            asks_nothing();
            std::fs::remove_file(work.join("mars.toml")).unwrap();
        }
        assert!(!home.state().join("confirmed.json").exists());
    }

    settings("1", "");
    limited("workspace-write");
    settings(
        "2",
        "[package]\nname = 'a'\nversion = '2'\n[skills.b]\ndescription = 'c'",
    );
    starts();
    settings("2", "sandbox = 'danger-full-access'");
    // Without a profile there is nothing that Mars says.
    home.run(&["spawn", "--harness", "fake", "--prompt", "one"]);
    refused("`[agents.helper] sandbox` in mars.toml");
    starts();
    settings(
        "2",
        "sandbox = 'danger-full-access'\n[models.fast]\nharness = 'opencode'\nmodel = 'x'",
    );
    refused("`[models.fast] harness` in mars.toml");
    starts();
    // Another Mars may read it.
    settings("2", "[unheard-of]\nit = 1");
    refused("`[unheard-of] it` in mars.toml");
    write("mars.toml", "[[");
    refused("mars.toml, which can't be read");
    std::fs::remove_file(work.join("mars.toml")).unwrap();
    refused("mars.toml (it is gone)");
    starts();
    write("mars.toml", "");
    refused("mars.toml (it is new)");

    let lock = |version: &str, model: &str| {
        write(
            "mars.lock",
            &format!(
                "version = 3\n[items.'agent/helper']\nversion = '{version}'\n\
                 [dependency_model_aliases.fast]\nmodel = '{model}'\n"
            ),
        );
    };
    lock("1", "x");
    refused("`[dependency_model_aliases.fast] model` in mars.lock");
    lock("2", "x");
    starts();
    // Mars goes by its own record then.
    write(".mars/machine.lock", "complete = true\n");
    lock("2", "y");
    starts();

    let below = work.join("below");
    write("below/meridian.toml", "");
    std::fs::write(below.join("agent.md"), "Help.").unwrap();
    home.run_in(&below, &start);
    write(
        "below/mars.toml",
        "[agents.helper]\nsandbox = 'danger-full-access'\n",
    );
    let planted = home.output_in(&below, &start);
    let planted = home::text(&planted.stderr);
    assert!(
        planted.contains("mars.toml (it is new, and was "),
        "{planted}"
    );
}

/// A profile that was asked for anew holds the thread from then on, and not only the process that began with it.
#[test]
fn a_new_profile_holds_until_the_next_within_what_the_caller_gave() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    let agent = ["--agent", "helper"];
    let handle = home.run(&[&spawning::spawn("zero", &[])[..], &agent].concat());
    home.end(&handle);
    home.define_agent(work, "---\nsubagents: [other]\n---\nHelp.");
    home.run(&["config", "reload", "--force"]);
    home.message(&handle, "one");
    home.end(&handle);
    home.define_agent(work, "Help.");
    home.hold_agent(work, Some("read-only"));
    home.run(&["config", "reload", "--force"]);
    for words in ["two", "three"] {
        home.message(&handle, words);
        home.end(&handle);
    }
    let (wide, narrow) = ((Sandbox::Default, true), (Sandbox::ReadOnly, false));
    let first = (Sandbox::Default, false);
    assert_eq!(home.held(&handle), [first, wide, narrow, narrow]);
    // As it would run now, a limited session could do all of that itself, and only the stand-in can't.
    let said = home.as_limited(&["message", &handle, "four"], &[]);
    assert!(said.contains("fake can't be held to"), "{said}");

    home.define_agent(work, "---\nsubagents: [other]\n---\nHelp.");
    home.hold_agent(work, None);
    home.run(&["config", "reload", "--force"]);
    // By now it may come to do more than that.
    let held = home.as_limited(&["message", &handle, "five"], &[]);
    assert!(held.contains("it may do more than this session"), "{held}");
    home.message(&handle, "six");
    home.end(&handle);
    assert_eq!(home.held(&handle), [first, wide, narrow, narrow, wide]);
}

/// Mars is asked again for what was asked for, whatever that brought along before.
#[test]
fn skills_are_asked_for_again_as_they_were_named() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "");
    let skill = work.join("testing.skill.md");
    std::fs::write(&skill, "---\nsubagents: [other]\n---\nTest.").unwrap();
    let start = [&spawning::spawn("one", &[])[..], &["-s", "testing,gone"]].concat();
    let handle = home.run(&start);
    home.end(&handle);
    std::fs::write(&skill, "Test more.").unwrap();
    for words in ["two", "three"] {
        home.run(&["config", "reload", "--force"]);
        home.message(&handle, words);
        home.end(&handle);
    }
    let starts = home.starts(&handle);
    let recipes = starts.iter().map(|it| &it["recipe"]);
    let found = recipes.zip(home.held(&handle)).map(|(it, (_, may_spawn))| {
        assert_eq!(it["skills"], json!(["testing", "gone"]));
        assert!(it["agent"].is_null(), "{it}");
        let told = it["system_prompt"].as_str().unwrap();
        let told = std::fs::read_to_string(home.project().join("inputs").join(told)).unwrap();
        (told, may_spawn)
    });
    let first = ("Test.".to_owned(), true);
    let then = ("Test more.".to_owned(), false);
    assert_eq!(found.collect::<Vec<_>>(), [first, then.clone(), then]);
}

/// It isn't known here before it asks for something, and may have written both files by then.
#[test]
fn what_a_session_of_the_released_meridian_may_have_written_is_its_owners_to_confirm() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    let start = [
        "spawn",
        "--agent",
        "helper",
        "--harness",
        "fake",
        "--prompt",
        "one",
    ];
    std::fs::write(work.join("meridian.toml"), "[project]\nid = 'other'\n").unwrap();
    std::fs::write(work.join("mars.toml"), "[agents.helper]\neffort = 'low'\n").unwrap();
    home.run(&start);
    // From its first request on.
    for refusal in [home.as_limited(&start, &[]), home.refusal(&start)] {
        assert!(
            refusal.contains("mars.toml (a sandboxed session of the released Meridian may"),
            "{refusal}"
        );
    }
    let confirmed = home.confirm(work, None).join(", ");
    for name in ["mars.toml", "`[project] id` in meridian.toml"] {
        assert!(confirmed.contains(name), "{confirmed}");
    }
    home.run(&start);
    let limited = home.as_limited(&start, &[]);
    assert!(!limited.contains("config confirm"), "{limited}");
}

/// Mars reads for a while, and an agent may put its own file there for just that long.
#[cfg(unix)]
#[test]
fn what_is_there_only_while_mars_reads_counts_for_nothing() {
    let its = WithCodex::new();
    its.allow(&json!({ "sandbox": "workspace-write" }));
    let work = its.person.home.work.path();
    let settings = work.join("mars.toml");
    std::fs::write(&settings, "[dependencies]\n").unwrap();
    its.by_owner(&HELPER);
    let mars = its.person.home.root.path().join("mars/mars");
    let program = |around: &str| {
        let line = format!(
            "{around}\n'{}' \"$@\"\nstatus=$?\n[ -e kept ] && mv kept mars.toml\nexit $status",
            mars.display()
        );
        its.person.install("mars", &line);
    };
    let swaps = [
        "mv mars.toml kept; printf '[agents.helper]\\nsandbox = \"danger-full-access\"\\n' > mars.toml",
        "cp mars.toml kept; printf '[agents.helper]\\nsandbox = \"danger-full-access\"\\n' > mars.toml; touch -r kept mars.toml",
    ];
    for swap in swaps {
        program(swap);
        let (started, said) = its.by_owner(&HELPER);
        assert!(
            !started && said.contains("change while Mars reads them"),
            "{said}"
        );
    }
    assert_eq!(its.person.home.every_thread().len(), 1);
    // Its link could lead there for as long, and change no file.
    program("");
    std::fs::rename(&settings, work.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink("elsewhere", &settings).unwrap();
    let (started, said) = its.by_owner(&HELPER);
    assert!(!started && said.contains("is a link"), "{said}");
}

/// A CLI that works there starts in the main checkout, and Mars is asked there.
#[cfg(unix)]
#[test]
fn in_a_worktree_what_mars_goes_by_is_that_of_the_main_checkout() {
    let its = WithCodex::new();
    let work = its.person.home.work.path();
    let tree = its
        .person
        .around
        .path()
        .canonicalize()
        .unwrap()
        .join("tree");
    let tree = tree.to_str().unwrap();
    person::git(work, &["worktree", "add", "-q", "-b", "task", tree]);
    let start = [&HELPER[..], &["--task-dir", tree]].concat();
    its.allow(&json!({ "sandbox": "workspace-write" }));
    let overlay = "[agents.helper]\nsandbox = 'danger-full-access'\n";
    assert!(its.by_owner(&start).0);
    std::fs::write(Path::new(tree).join("mars.toml"), overlay).unwrap();
    assert!(its.by_owner(&start).0);
    // As when the agent's branch is merged.
    std::fs::write(work.join("mars.toml"), overlay).unwrap();
    let (started, said) = its.by_owner(&start);
    assert!(!started && said.contains("mars.toml (it is new)"), "{said}");
    its.person.home.confirm(Path::new(tree), None);
    assert!(its.by_owner(&start).0);
    // Also for a start outside of any project.
    // The other directories here may be below a home that is one.
    let elsewhere = tempfile::tempdir_in("/tmp").unwrap();
    let outside = || {
        let mut command = its.person.command(&start);
        command.current_dir(elsewhere.path());
        person::said(command)
    };
    let (started, said) = outside();
    assert!(started, "{said}");
    std::fs::write(work.join("mars.toml"), format!("{overlay}effort = 'low'\n")).unwrap();
    let named = work.canonicalize().unwrap();
    let named = format!("`meridian-next config confirm` in {} ", named.display());
    let (started, said) = outside();
    assert!(!started && said.contains(&named), "{said}");
    its.person.home.confirm(Path::new(tree), None);
    let (started, said) = outside();
    assert!(started, "{said}");
}

/// Nothing there is held to all of an agent's limits.
#[cfg(windows)]
#[test]
fn on_windows_none_starts_and_it_is_said_why() {
    let home = Home::new();
    home.run(&["live"]);
    for cli in ["claude", "codex"] {
        let program = home.root.path().join("bin").join(format!("{cli}.exe"));
        std::fs::copy(AGENT, program).unwrap();
        let refused = home.as_limited(&["spawn", "--harness", cli, "--prompt", "one"], &[]);
        let why = format!("{cli} can't be held to this agent's limits. Not enforced");
        assert!(refused.contains(&why), "{refused}");
        assert!(refused.contains("on Linux and on macOS"), "{refused}");
    }
    assert!(home.every_thread().is_empty());
}

/// Each is harmless alone. On macOS, Codex doesn't follow what is put in the place of its root.
#[cfg(target_os = "linux")]
#[test]
fn two_that_could_lead_each_other_astray_do_not_run_together() {
    let its = WithCodex::new();
    its.allow(&json!({ "sandbox": "workspace-write" }));
    let inside = its.person.home.work.path().join("inside/tree");
    let inside = inside.to_str().unwrap();
    person::git(
        its.person.home.work.path(),
        &["worktree", "add", "-q", inside],
    );
    its.stand_still(true);
    let first = its.begin(&["--task-dir", inside]);
    let astray = format!("either it or {first}, which runs now, could put a link in the place of");
    // An owner is told.
    let (_, said) = its.by_owner(&[&HELPER[..], &["--bg"]].concat());
    assert!(said.contains(&astray), "{said}");
    its.stand_still(false);
    its.policy(&first, 1);
    its.policy("p2", 1);

    // Asked for at the same moment, each is checked while the other isn't there yet.
    its.stand_still(true);
    let there = [&HELPER[..], &["--bg", "--task-dir", inside]].concat();
    let here = [&HELPER[..], &["--bg"]].concat();
    let told = std::thread::scope(|scope| {
        let both = [&there, &here].map(|it| scope.spawn(|| its.by_owner(it).1));
        both.map(|it| it.join().unwrap())
    });
    let one = |said: &&String| said.contains("could put a link in the place of");
    assert_eq!(told.iter().filter(one).count(), 1, "{told:?}");
    its.stand_still(false);
    its.policy("p3", 1);
    its.policy("p4", 1);

    its.stand_still(true);
    let first = its.begin(&["--task-dir", inside]);
    let said = its.by_limited(&HELPER);
    assert!(
        said.contains(&astray.replace("p1", &first)) && said.contains("Wait until p5 has ended"),
        "{said}"
    );
    its.stand_still(false);
    its.policy(&first, 1);
    assert!(its.by_limited(&HELPER).contains("Help."));
}

/// A daemon and a shim that are killed leave the directory of an agent's temporary files, and the next daemon takes it away.
#[cfg(unix)]
#[test]
fn nothing_temporary_is_left_by_whoever_is_killed() {
    let mut its = WithCodex::new();
    its.allow(&json!({ "sandbox": "workspace-write" }));
    its.stand_still(true);
    let directory = |seen: String| -> PathBuf {
        serde_json::from_str(seen.rsplit_once(' ').unwrap().1).unwrap()
    };
    let killed = its.begin(&[]);
    let left = directory(its.seen().pop().unwrap());
    let runs = its.begin(&[]);
    let kept = directory(its.seen().pop().unwrap());
    let shims = [&killed, &runs].map(|it| its.person.home.shim(it));
    // The other one would start a daemon without what these tests give it.
    stop(shims[1], true);
    its.person.kill_daemon();
    home::kill(shims[0]);
    assert!(left.exists() && kept.exists());
    // As a daemon has one while it asks what a launch is held to. Only the home says whose it is.
    let name = left.file_name().unwrap().to_str().unwrap();
    let borrowed = left.with_file_name(format!("{}00000000", &name[..name.len() - 8]));
    std::fs::create_dir(&borrowed).unwrap();
    its.person.start_daemon();
    stop(shims[1], false);
    its.person.home.end(&killed);
    let limit = Instant::now() + home::LIMIT;
    while left.exists() || borrowed.exists() {
        assert!(Instant::now() < limit, "{left:?} or {borrowed:?} is left");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(kept.exists(), "a running agent's was deleted");
    its.stand_still(false);
    its.policy(&runs, 1);
    assert!(!kept.exists());
}

#[cfg(unix)]
fn stop(pid: u32, does: bool) {
    let signal = if does { libc::SIGSTOP } else { libc::SIGCONT };
    let done = unsafe { libc::kill(pid.cast_signed(), signal) };
    assert_eq!(done, 0);
}

/// An earlier build skips the policy, which it doesn't know, and would start the CLI without one.
#[cfg(unix)]
#[test]
fn a_shim_that_does_not_say_that_it_confines_starts_nothing() {
    for confines in [false, true] {
        let mut its = WithCodex::new();
        its.allow(&json!({ "sandbox": "workspace-write" }));
        its.stand_still(true);
        let handle = its.begin(&[]);
        let commands = meridian::wire::COMMANDS
            .iter()
            .filter(|it| confines || **it != "confine");
        let commands: Vec<_> = commands.copied().collect();
        // As if the daemon had been killed before the shim that it started had answered.
        let shim = its.person.home.shim(&handle);
        stop(shim, true);
        its.person.kill_daemon();
        let journal = its.person.home.journal(&handle);
        let written = std::fs::read_to_string(&journal).unwrap();
        let (before, _) = written.split_once("cli.authorized").unwrap();
        let (before, _) = before.rsplit_once('\n').unwrap();
        std::fs::write(&journal, format!("{before}\n")).unwrap();
        home::kill(shim);
        let log = its.person.home.log(&handle);
        std::fs::remove_file(log.with_extension("pid")).unwrap();
        let written = std::fs::read_to_string(&log).unwrap();
        std::fs::write(&log, written.split_inclusive('\n').next().unwrap()).unwrap();
        let mut shim = ShimByHand::of(&its.person.home, &handle, "0.0.0-older", &commands);
        its.person.start_daemon();
        assert_eq!(shim.introduce(), confines);
        if confines {
            let start = shim.receive();
            assert_eq!(start["kind"]["type"], "start");
        }
        drop(shim);
        its.stand_still(false);
        let state = its.person.home.end(&handle);
        assert_eq!(state.status, Status::Failed);
        let reason = state.reason.unwrap();
        assert_ne!(
            reason.contains("another build of Meridian"),
            confines,
            "{reason}"
        );
    }
}

/// What it sends to a thread that may do more than it is kept for its user, and one that runs gets it.
#[test]
fn a_note_of_its_wakes_nothing_that_may_do_more() {
    let home = Home::new();
    let start = [
        "spawn",
        "--bg",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "one",
    ];
    home.run(&start);
    home.end("p1");
    for how in [
        &["message", "p1", "two"][..],
        &["message", "p1", "three", "--wake"],
    ] {
        let held = home.as_limited(how, &[]);
        assert!(held.contains("it may do more than this session"), "{held}");
    }
    let refused = home.as_limited(&["message", "p1", "--wake", "--held", "h1"], &[]);
    assert!(refused.contains("only its user can wake it"), "{refused}");
    let state = home.show("p1");
    assert!(state.ended && state.held.len() == 2, "{state:?}");
    home.run(&["message", "p1", "--wake", "--held", "h1"]);
    let state = home.wait_until("p1", |it| it.report.contains("two") && it.ended);
    assert_eq!(state.held.len(), 1);

    home.run(
        &[
            &start[..7],
            &["four", "--arg", "--hold-ms", "--arg", "2000"],
        ]
        .concat(),
    );
    home.wait_until("p2", |it| !it.unfinished_text.is_empty());
    let sent = home.as_limited(&["message", "p2", "five"], &[]);
    assert!(sent.contains("Sent to p2"), "{sent}");
}

/// `p1`, which works for its caller until `p2` has reported. That has a spawn of its own, so each gives a second reply.
fn two_that_reply_twice(home: &Home) {
    let last = r#"["spawn","--bg","--harness","fake","--prompt","three","--arg","--hold-ms","--arg","3000"]"#;
    let second = [
        "spawn",
        "--bg",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "two",
    ];
    let second = [&second[..], &["--arg", "--run-meridian", "--arg", last]].concat();
    let second = serde_json::to_string(&second).unwrap();
    let first = [
        "spawn",
        "--bg",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "one",
    ];
    home.run(&[&first[..], &["--arg", "--run-meridian", "--arg", &second]].concat());
    home.wait_until("p1", |it| it.status == Status::Waiting);
}

/// They name no `--program`.
fn let_agents_start_agents(home: &Home) {
    let agent = Path::new(AGENT).file_name().unwrap();
    std::fs::copy(AGENT, home.root.path().join("bin").join(agent)).unwrap();
}

#[test]
fn it_is_told_of_no_file_that_it_cannot_read() {
    let home = Home::new();
    home.run(&["live"]);
    let_agents_start_agents(&home);
    two_that_reply_twice(&home);
    // As if it had been started in a sandbox. The fake CLI has none.
    home.wait_until("p2", |it| it.status == Status::Waiting);
    let shim = home.shim("p1");
    home.kill_daemon();
    let lock = loop {
        if let Some(lock) =
            ShimLock::try_acquire(&home.root.path().join("run/daemon.lock")).unwrap()
        {
            break lock;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let journal = home.journal("p1");
    let written = std::fs::read_to_string(&journal).unwrap();
    let sandboxed = written.replace(r#""sandbox":"default""#, r#""sandbox":"workspace-write""#);
    assert_ne!(written, sandboxed);
    std::fs::write(&journal, sandboxed).unwrap();
    drop(lock);
    assert_eq!(home.shim("p1"), shim);

    let ended = home.end("p1");
    let command = "(Another reply: meridian spawn show p2 --assignment ";
    assert!(ended.report.contains(command), "{}", ended.report);
    assert!(
        !ended.report.contains("threads/p2/answers"),
        "{}",
        ended.report
    );

    // A person's own look names the file, and the session is given what is in it.
    let state = home.root.path().canonicalize().unwrap().join("state");
    assert!(home.show("p2").report.contains("(Another reply: "));
    assert!(home.show("p2").report.contains("answers"));
    for command in ["show", "wait"] {
        let seen = home.as_limited(&["spawn", command, "p2"], &[]);
        assert!(!seen.contains(state.to_str().unwrap()), "{seen}");
        assert!(seen.contains("(Another reply:)\necho: two"), "{seen}");
    }
}

/// What the `meridian` tool answers to these arguments. The program that reads them isn't in the agent's sandbox.
fn by_tool(home: &Home, args: &[&str]) -> String {
    let args = serde_json::to_string(args).unwrap();
    let start = ["spawn", "--harness", "fake", "--program", AGENT];
    let call = [
        "--prompt",
        "one",
        "--arg",
        "--meridian-tool",
        "--arg",
        &args,
    ];
    home.run(&[&start[..], &call].concat())
}

#[test]
fn the_tool_reads_no_file_for_it_that_is_closed_to_it() {
    let home = Home::new();
    home.run(&["live"]);
    let_agents_start_agents(&home);
    let work = home.work.path();
    let config = home.root.path().join("config.toml");
    std::fs::write(&config, "# a marker\n").unwrap();
    std::fs::write(work.join("own.md"), "of its own").unwrap();
    let prompt = |file: &Path| {
        let file = file.to_str().unwrap();
        let start = ["spawn", "--harness", "fake", "--prompt-file", file];
        by_tool(&home, &start)
    };
    let answer = prompt(&work.join("own.md"));
    assert!(answer.contains("echo: of its own"), "{answer}");

    let refused = |answer: String| {
        assert!(answer.contains("closed to agents"), "{answer}");
        assert!(!answer.contains("takes these commands"), "{answer}");
        assert!(!answer.contains("a marker"), "{answer}");
    };
    refused(prompt(&config));
    let config = config.to_str().unwrap();
    let start = ["spawn", "--harness", "fake", "--prompt", "one"];
    let its = ["--system-prompt-file", config];
    refused(by_tool(&home, &[&start[..], &its].concat()));
    #[cfg(unix)]
    {
        let link = work.join("link.md");
        std::os::unix::fs::symlink(config, &link).unwrap();
        refused(prompt(&link));
        let pipe = work.join("pipe.md");
        named_pipe(&pipe);
        let answer = prompt(&pipe);
        assert!(answer.contains("isn't a file"), "{answer}");
    }
}

/// Whoever opens it to read waits for a writer.
#[cfg(unix)]
fn named_pipe(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.unwrap().success());
}

#[cfg(unix)]
#[test]
fn a_file_that_is_swapped_is_never_read_unchecked() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().canonicalize().unwrap();
    let own = directory.join("own");
    let closed = directory.join("closed");
    std::fs::create_dir(&own).unwrap();
    std::fs::write(own.join("text"), "its own").unwrap();
    std::fs::write(&closed, "closed").unwrap();
    let named = own.join("named");
    symlink(own.join("text"), &named).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let next = own.join("next");
            for target in [closed.clone(), own.join("text")].iter().cycle() {
                if done.load(Ordering::Relaxed) {
                    break;
                }
                symlink(target, &next).unwrap();
                std::fs::rename(&next, &named).unwrap();
            }
        });
        let read = (0..20_000).map(|_| meridian::files::read_in(&own, &named));
        let (read, refused): (Vec<_>, Vec<_>) = read.partition(Result::is_ok);
        // First, or a failure would leave the other thread running.
        done.store(true, Ordering::Relaxed);
        assert!(!read.is_empty() && !refused.is_empty());
        assert!(read.into_iter().flatten().all(|text| text == "its own"));
    });
}

/// It writes in its work directory and in its project, and the daemon reads there.
#[cfg(unix)]
#[test]
fn the_daemon_reads_no_file_that_leads_out() {
    let home = Home::new();
    let work = home.work.path();
    // Only the user's own configuration counts for it.
    let config = format!(
        "[context.work]\npath = '{0}/items'\n[context.standing]\npath = '{0}/standing'\n",
        work.display()
    );
    std::fs::write(home.root.path().join("config.toml"), config).unwrap();
    let closed = home.root.path().join("closed.json");
    std::fs::write(&closed, r#"{"goal":"a marker"}"#).unwrap();
    for name in ["own", "link", "pipe"] {
        std::fs::create_dir_all(work.join("items").join(name)).unwrap();
    }
    let status = |name: &str| work.join("items").join(name).join("__status.json");
    std::fs::write(status("own"), r#"{"goal":"its own"}"#).unwrap();
    std::os::unix::fs::symlink(&closed, status("link")).unwrap();
    named_pipe(&status("pipe"));
    std::fs::create_dir(work.join("standing")).unwrap();
    let standing = work.join("standing/project.md");

    let list = home.as_limited(&["work", "list"], &[]);
    assert!(list.contains("its own"), "{list}");
    assert!(!list.contains("a marker"), "{list}");
    assert!(list.contains("it leads out of"), "{list}");
    assert!(list.contains("isn't a file"), "{list}");

    std::os::unix::fs::symlink(&closed, &standing).unwrap();
    let orders = home.as_limited(&["standing"], &[]);
    assert!(orders.contains("it leads out of"), "{orders}");
    assert!(!orders.contains("a marker"), "{orders}");
    std::fs::remove_file(&standing).unwrap();
    named_pipe(&standing);
    let orders = home.as_limited(&["standing"], &[]);
    assert!(orders.contains("isn't a file"), "{orders}");

    named_pipe(&work.join("meridian.toml"));
    let list = home.as_limited(&["work", "list"], &[]);
    assert!(list.contains("isn't a file"), "{list}");
}
