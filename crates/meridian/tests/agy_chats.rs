//! A person's Antigravity, with a stand-in for it: whose conversation is whose, what a chat leaves of itself among the
//! person's files, and how reports and messages get in. `live_agy_chat.rs` asks the real one.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::Chat;
use home::{Home, kill, output_of, said_by, text};
use meridian::wire::HeldUp;
use serde_json::{Value, json};
use spawning::wait_for;
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const AGY: [&str; 4] = [
    "--harness",
    "agy",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
];
const SPAWN: [&str; 6] = ["spawn", "--bg", "--harness", "fake", "--prompt", "hello"];

/// With a home of the person's own.
struct Person {
    home: Home,
    own: PathBuf,
}

impl Person {
    fn new() -> Self {
        let home = Home::new();
        let own = home.work.path().join("person");
        fs::create_dir(&own).unwrap();
        Self { home, own }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.home.command(args);
        command.env("HOME", &self.own).env("USERPROFILE", &self.own);
        command
    }

    fn chat(&self, args: &[&str]) -> Chat {
        Chat::start_with(self.command(args))
    }

    fn refusal(&self, args: &[&str]) -> String {
        let output = said_by(&mut self.command(args));
        assert!(!output.status.success(), "{args:?} was taken");
        text(&output.stderr)
    }

    fn save(&self, path: &str, text: &str) {
        let path = self.own.join(".gemini").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Every file of theirs, with what is in it.
    fn files(&self) -> BTreeMap<PathBuf, String> {
        let mut files = BTreeMap::new();
        let mut directories = vec![self.own.clone()];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => directories.push(path),
                    false => {
                        let text = fs::read_to_string(&path).unwrap();
                        files.insert(path, text);
                    }
                }
            }
        }
        files
    }

    /// One of which [`end`] gives what `meridian-next` said beside it.
    fn chat_heard(&self, args: &[&str]) -> Chat {
        let mut command = self.command(args);
        command.stderr(Stdio::piped());
        Chat::start_with(command)
    }

    /// The directory that this chat's process had in the place of `~/.gemini`.
    fn links(&self, handle: &str, process: u32) -> PathBuf {
        let thread = self.home.journal(handle);
        let thread = thread.parent().unwrap();
        thread.join("procs").join(format!("{process}.links"))
    }
}

/// What the person reads once it is over.
fn end(mut chat: Chat) -> String {
    chat.enter("exit 0");
    let output = output_of(chat.next);
    assert!(output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

fn given(chat: &Chat) -> Vec<String> {
    serde_json::from_str(&chat.given).unwrap()
}

/// The rules that it has unasked, in its `--settings`.
fn allowed(chat: &Chat) -> Value {
    let given = given(chat);
    let mut settings = given.iter().skip_while(|it| *it != "--settings");
    let settings = settings.nth(1).unwrap();
    assert_eq!(
        given.iter().filter(|it| it.contains("--settings")).count(),
        1
    );
    let mut settings: Value = serde_json::from_str(settings).unwrap();
    settings["permissions"]["allow"].take()
}

/// What Meridian's tool answers an agent in this conversation, and whether it did what it was asked.
fn tool(chat: &mut Chat, conversation: &str, args: &[&str]) -> (String, bool) {
    chat.enter(&format!("tool {conversation} {}", json!({ "args": args })));
    chat.tool_answer()
}

#[test]
fn an_agy_chat_is_followed_from_one_conversation_to_the_next() {
    let person = Person::new();
    let home = &person.home;
    let mut chat = person.chat(&AGY);
    assert_eq!(home.show("c1").native_id, None, "it has begun none yet");
    let (refused, done) = tool(&mut chat, "a", &SPAWN);
    assert!(!done && refused.contains("does not hold"), "{refused}");
    chat.enter("show a");
    home.wait_until("c1", |it| it.native_id.as_deref() == Some("a"));
    assert_eq!(tool(&mut chat, "a", &SPAWN), ("p1".to_owned(), true));

    chat.enter("show b");
    home.wait_until("c1", |it| it.moved_to.as_deref() == Some("c2"));
    assert_eq!(tool(&mut chat, "b", &SPAWN), ("p2".to_owned(), true));
    let parents = ["p1", "p2"].map(|it| home.show(it).parent.unwrap());
    assert_eq!(parents, ["c1", "c2"]);
    assert_eq!(home.show("c2").moved_from.as_deref(), Some("c1"));
    chat.enter("env _MERIDIAN_AGY_RUNNER");
    assert_eq!(
        chat.json(),
        "1",
        "Python Meridian's plugin would take it for its own"
    );

    // Its client is the program that started it, and nothing inside.
    chat.enter("bridge");
    let heard = chat.json();
    assert_eq!(heard["answer"], "refused", "{heard}");
    let why = heard["message"].as_str().unwrap();
    assert!(why.contains("another program follows it"), "{why}");

    // A daemon that comes later is told where the chat has gone meanwhile.
    home.kill_daemon();
    said_by(&mut person.command(&["spawn", "list"])); // The new one has the same home directory.
    chat.enter("show a");
    home.wait_until("c1", |it| it.moved_to.is_none());
    assert_eq!(home.show("c1").moved_from, None);
    chat.exit();

    let journal = fs::read_to_string(home.journal("c1")).unwrap();
    assert!(journal.contains(r#""shim_key":"""#), "{journal}");
    let again = person.chat(&["--continue", "c1"]);
    let given = given(&again);
    let resumed = given.iter().skip_while(|it| *it != "--conversation");
    assert_eq!(resumed.take(2).collect::<Vec<_>>(), ["--conversation", "a"]);
    let directory = given.iter().find(|it| it.starts_with("--gemini_dir="));
    assert!(directory.unwrap().ends_with("2.links"), "{given:?}");
    again.exit();
}

#[test]
fn an_agy_chat_leaves_a_persons_files_as_they_are() {
    let person = Person::new();
    person.save("settings.json", "top");
    person.save("config/config.json", "{}");
    person.save("config/skills/theirs/SKILL.md", "a skill");
    person.save("config/plugins/theirs/plugin.json", r#"{"name":"theirs"}"#);
    person.save("config/plugins.json", r#"{"entries":[]}"#);
    let allow = json!({ "permissions": { "allow": ["command(echo)"], "deny": ["command(rm)"] } });
    person.save("antigravity-cli/settings.json", &allow.to_string());
    person.save("config/mcp_config.json", "");
    person.save("config/.migrated", "");
    let before = person.files();

    let mut chat = person.chat_heard(&AGY);
    let ours = "mcp(meridian-next-chat_meridian/*)";
    assert_eq!(allowed(&chat), json!(["command(echo)", ours]));
    let links = person.links("c1", 1);
    let through = |path: &str| fs::read_to_string(links.join(path)).unwrap();
    assert_eq!(through("settings.json"), "top");
    assert!(through("config/plugins/theirs/plugin.json").contains("theirs"));
    let registered: Value = serde_json::from_str(&through("config/plugins.json")).unwrap();
    let theirs = person.own.join(".gemini/config/plugins.json");
    let inherited = registered["inherits"][0]["path"].as_str().unwrap();
    assert_eq!(Path::new(inherited), theirs);
    // What is saved through a link is theirs, and what stands beside the links isn't.
    for path in ["antigravity-cli/history", "config/plugins/new"] {
        fs::write(links.join(path), "kept").unwrap();
    }
    for name in ["config.json", "hooks.json"] {
        chat.enter(&format!("save {name} {{\"new\":true}}"));
        assert_eq!(chat.line(), "saved");
    }
    fs::remove_dir_all(links.join("config/skills")).unwrap();
    let said = end(chat);
    for what in [
        "config.json is another one than yours",
        "hooks.json is only here",
        "skills is gone here",
    ] {
        assert!(said.contains(what), "{what}: {said}");
    }
    assert!(
        !said.contains(".meridian-next") && !said.contains("plugins"),
        "{said}"
    );
    for path in ["antigravity-cli/history", "config/plugins/new"] {
        fs::remove_file(person.own.join(".gemini").join(path)).unwrap();
    }
    fs::remove_dir(person.own.join(".gemini/config/projects")).unwrap();
    // Where `agy` writes how to reach it, but on Linux.
    let _ = fs::remove_dir_all(person.own.join(".gemini/antigravity-cli/daemon"));
    assert_eq!(person.files(), before);

    // Whoever clears it away deletes nothing of theirs.
    fs::remove_dir_all(links).unwrap();
    assert_eq!(person.files(), before);
}

/// Only its own, that is: a plugin about Meridian that the person has or turned off is another one.
#[test]
fn an_agy_chat_isnt_opened_without_meridians_plugin() {
    let person = Person::new();
    let off = |name: &str| json!({ "plugins": { name: { "enabled": false } } }).to_string();
    person.save("config/plugins/meridian-next/plugin.json", "{}");
    person.save("config/config.json", &off("meridian-next"));
    assert_eq!(end(person.chat_heard(&AGY)), "");

    person.save("config/config.json", &off("meridian-next-chat"));
    let refused = person.refusal(&AGY);
    assert!(refused.contains("config.json turns off"), "{refused}");
    person.save("config/config.json", "{}");
    person.save("config/plugins/meridian-next-chat/plugin.json", "{}");
    let refused = person.refusal(&AGY);
    assert!(refused.contains("needs that name"), "{refused}");
    for handle in ["c2", "c3"] {
        assert!(
            !person.links(handle, 1).exists(),
            "it was made all the same"
        );
    }
}

/// Such as one of which only the configuration was restored.
#[test]
fn an_agy_chats_conversations_are_the_persons_whatever_their_home_lacks() {
    let person = Person::new();
    person.save("config/.migrated", "");
    person.save("config/mcp_config.json", "");
    let mut chat = person.chat_heard(&AGY);
    chat.enter("show a");
    let home = &person.home;
    home.wait_until("c1", |it| it.native_id.as_deref() == Some("a"));
    assert_eq!(end(chat), "");
    let theirs = person.own.join(".gemini/antigravity-cli/presence/a.lock");
    assert!(theirs.exists());
}

/// In a launch's directory `agy` would move them into that, and leave links there in the person's home.
#[test]
fn agy_moves_a_persons_files_only_in_their_own_home() {
    let person = Person::new();
    // Nobody ever ran it, and again.
    for _ in 0..2 {
        assert_eq!(end(person.chat_heard(&AGY)), "");
    }
    assert!(person.own.join(".gemini/config/projects").is_dir());

    let person = Person::new();
    person.save("antigravity-cli/rules/old.md", "a rule");
    person.save("antigravity-cli/hooks.json", "a hook");
    let mut command = person.command(&AGY);
    command.env("FAKE_NEVER_SET_UP", "1");
    let refused = text(&said_by(&mut command).stderr);
    assert!(refused.contains("Start agy once by itself"), "{refused}");
    assert!(!person.links("c1", 1).exists(), "it was made all the same");
    assert_eq!(end(person.chat_heard(&AGY)), "");
    let own = person.own.canonicalize().unwrap();
    for (path, text) in [("rules/old.md", "a rule"), ("hooks.json", "a hook")] {
        let path = own.join(".gemini/config").join(path);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert_eq!(path.canonicalize().unwrap(), path);
    }
}

#[test]
fn what_a_person_gives_agy_themselves_counts_too() {
    let person = Person::new();
    let saved = json!({ "permissions": { "allow": ["command(saved)"] } });
    person.save("antigravity-cli/settings.json", &saved.to_string());
    let start = |arg: &str| person.chat(&[&AGY[..], &["--arg", arg]].concat());
    let ours = "mcp(meridian-next-chat_meridian/*)";
    // Their list takes the place of the saved one, as it does without Meridian.
    let own = r#"{"permissions":{"allow":["command(own)"]}}"#;
    fs::write(person.home.work.path().join("own.json"), own).unwrap();
    for arg in [&format!("--settings={own}"), "-settings=own.json"] {
        let chat = start(arg);
        assert_eq!(allowed(&chat), json!(["command(own)", ours]), "{arg}");
        chat.exit();
    }
    let chat = start(r#"--settings={"theme":"dark"}"#);
    assert_eq!(allowed(&chat), json!(["command(saved)", ours]));
    assert!(chat.given.contains("dark"));
    chat.exit();
    // agy doesn't read such a file of theirs either.
    person.save("antigravity-cli/settings.json", "// mine\n{}");
    let chat = person.chat(&AGY);
    assert_eq!(allowed(&chat), json!([ours]));
    chat.exit();

    for (arg, why) in [
        ("--settings={", "can't read the --settings"),
        ("-gemini_dir=x", "can't be given"),
        ("--server", "can't be given"),
    ] {
        let refused = person.refusal(&[&AGY[..], &["--arg", arg]].concat());
        assert!(refused.contains(why), "{arg}: {refused}");
    }
}

#[test]
fn an_agy_chat_goes_by_its_agents_instructions_as_they_are_now() {
    let person = Person::new();
    let home = &person.home;
    let define = |text: &str| home.define_agent(home.work.path(), text);
    define("Say RUBY.");
    let rules = |chat: &mut Chat| {
        chat.enter("rules");
        chat.json().as_str().unwrap().to_owned()
    };
    let mut chat = person.chat(&[&AGY[..], &["--agent", "probe"]].concat());
    assert!(rules(&mut chat).contains("Say RUBY."));
    chat.enter("show a");
    home.wait_until("c1", |it| it.native_id.is_some());
    chat.exit();

    define("Say COBALT.");
    let mut chat = person.chat(&["--continue", "c1", "--model", "other"]);
    let now = rules(&mut chat);
    assert!(
        now.contains("Say COBALT.") && !now.contains("RUBY"),
        "{now}"
    );
    chat.exit();
}

/// A chat whose person had a turn in the conversation `a`, which has ended.
struct Lead<'a> {
    home: &'a Home,
    chat: Chat,
    /// What the model was asked while something else was read: the new texts of each call.
    asked: VecDeque<Vec<String>>,
}

impl<'a> Lead<'a> {
    fn new(person: &'a Person) -> Self {
        Self::with(person, person.command(&AGY))
    }

    fn with(person: &'a Person, command: Command) -> Self {
        let mut lead = Self {
            home: &person.home,
            chat: Chat::start_with(command),
            asked: VecDeque::new(),
        };
        // Its client has seen it before anything is saved, so that turn counts whoever answers its hook.
        lead.show("a");
        lead.turn("hello");
        lead
    }

    fn again(person: &'a Person) -> Self {
        let mut lead = Self {
            home: &person.home,
            chat: person.chat(&["--continue", "c1"]),
            asked: VecDeque::new(),
        };
        lead.show("a");
        // Its client is there and has looked, so its hook gets an answer. That it is `a` was so before.
        wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
        lead
    }

    fn enter(&mut self, line: &str) {
        self.chat.enter(line);
    }

    fn show(&mut self, conversation: &str) {
        self.enter(&format!("show {conversation}"));
        wait_for(|| {
            ["c1", "c2"].iter().any(|it| {
                self.home.threads().join(it).exists() && {
                    let state = self.home.show(it);
                    state.native_id.as_deref() == Some(conversation) && state.moved_to.is_none()
                }
            })
        });
    }

    /// The texts that are new to the model in its next call.
    fn model(&mut self) -> Vec<String> {
        if let Some(asked) = self.asked.pop_front() {
            return asked;
        }
        let line = self.chat.line();
        let asked = line.strip_prefix("MODEL ");
        serde_json::from_str(asked.unwrap_or_else(|| panic!("{line}"))).unwrap()
    }

    fn was_left_unread(&mut self) {
        assert_eq!(self.chat.line(), "UNREAD");
    }

    fn prompt(&mut self, text: &str) -> Vec<String> {
        self.enter(&format!("prompt {text}"));
        self.model()
    }

    fn turn(&mut self, text: &str) -> Vec<String> {
        let asked = self.prompt(text);
        self.enter("end normal");
        asked
    }

    /// Its agent has started a spawn that has reported this. A turn runs meanwhile.
    fn spawn(&mut self, report: &str) {
        let args = json!({ "args": ["spawn", "--bg", "--harness", "fake", "--prompt", report] });
        self.enter(&format!("tool a {args}"));
        let (said, done) = self.chat.tool_answer();
        assert!(done, "{said}");
        self.home.end(said.split_whitespace().next().unwrap());
    }

    /// In a turn of the person's that ends so.
    fn work(&mut self, report: &str, how: &str) {
        self.prompt("work");
        self.spawn(report);
        self.enter(&format!("end {how}"));
    }

    /// All that it was told before that is done by then.
    fn close(&mut self) {
        self.enter("close");
        assert_eq!(self.chat.line(), "closed");
    }

    fn held_up(&self) -> Option<HeldUp> {
        self.home.show("c1").chat_reports.unwrap().held_up
    }

    fn wait_settled(&self) {
        wait_for(|| {
            self.home
                .show("c1")
                .chat_reports
                .unwrap()
                .on_their_way
                .is_empty()
        });
    }
}

fn is_marked(text: &str) -> bool {
    text.contains("may have had this report before")
}

const WAKE: &str = "[Meridian] Wake signal.";

#[test]
fn a_report_begins_a_turn_of_its_own_in_agy() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.work("the work", "normal");
    let asked = lead.model();
    assert!(
        asked[0].contains("echo: the work") && !is_marked(&asked[0]),
        "{asked:?}"
    );
    assert!(!asked[0].contains("pressed Esc"), "{asked:?}");
    assert!(asked[1].starts_with(WAKE) && asked.len() == 2, "{asked:?}");
    wait_for(|| !lead.home.run(&["live"]).contains(" idle"));
    lead.enter("end normal");
    lead.wait_settled();
    wait_for(|| lead.home.run(&["live"]).contains(" idle"));

    // After an Esc too, and then it says so, once.
    lead.work("more", "esc");
    let asked = lead.model();
    assert!(asked[0].contains("pressed Esc") && asked[0].contains("echo: more"));
    lead.enter("end normal");
    lead.home.run(&["message", "c1", "a word"]);
    let asked = lead.model();
    assert!(asked[0].contains("a word") && !asked[0].contains("pressed Esc"));
    lead.enter("end normal");
    // It names no spawn that is on its way.
    wait_for(|| lead.home.count("c1", "reports.confirmed") == 3);
    lead.chat.exit();
}

#[test]
fn a_report_goes_along_with_the_prompt_for_which_agy_waits() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.work("the work", "fail");
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    // The summary would swallow it.
    assert_eq!(lead.prompt("/compact").len(), 1);
    lead.enter("end compact");
    assert!(
        lead.model()[0].contains("echo: the work"),
        "it comes after that"
    );
    lead.enter("end fail");
    lead.wait_settled();

    lead.work("more", "fail");
    let asked = lead.turn("go on");
    assert!(
        asked[0] == "go on" && asked[1].contains("echo: more"),
        "{asked:?}"
    );
    assert!(!is_marked(&asked[1]));
    lead.wait_settled();

    // A prompt that came before the message takes what that was for.
    lead.enter("unread");
    lead.home.run(&["message", "c1", "a word"]);
    lead.was_left_unread();
    let asked = lead.turn("again");
    assert!(asked[1].contains("a word"), "{asked:?}");
    lead.wait_settled();
    assert_eq!(lead.home.count("c1", "reports.lost"), 0);
    lead.chat.exit();
}

/// It is said to have arrived only if it did, and what would fail again waits for the person.
#[test]
fn a_report_that_agy_never_took_comes_with_the_next_prompt() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.enter("lose");
    lead.work("the work", "normal");
    let asked = lead.model();
    assert!(asked[0].starts_with(WAKE) && asked.len() == 1, "{asked:?}");
    lead.enter("end normal");
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    let asked = lead.turn("go on");
    assert!(
        asked[1].contains("echo: the work") && !is_marked(&asked[1]),
        "{asked:?}"
    );
    lead.wait_settled();

    // No turn came for the message, as after an Esc in the wrong instant.
    lead.enter("unread");
    lead.work("more", "normal");
    lead.was_left_unread();
    let began = Instant::now();
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    assert!(began.elapsed() > Duration::from_secs(8));
    let asked = lead.turn("again");
    assert!(
        asked[1].contains("echo: more") && !is_marked(&asked[1]),
        "{asked:?}"
    );
    lead.wait_settled();
    lead.chat.exit();
}

#[test]
fn a_report_that_agy_may_have_summed_up_comes_once_more() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.enter("summarize");
    lead.work("the work", "normal");
    assert!(lead.model().is_empty(), "the model has only the summary");
    lead.enter("end normal");
    let asked = lead.model();
    assert!(
        asked[0].contains("echo: the work") && is_marked(&asked[0]),
        "{asked:?}"
    );
    lead.enter("end normal");
    lead.wait_settled();
    lead.chat.exit();
}

/// The last line of a text is looked for, so no cut goes through that: with these lengths it would be in its midst.
#[test]
fn a_long_text_that_agy_took_arrived() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.work(&"X".repeat(46_920), "normal");
    assert!(lead.model().len() > 2, "it goes in as parts");
    lead.enter("end normal");
    lead.wait_settled();
    assert_eq!(lead.home.count("c1", "reports.confirmed"), 1);
    lead.home.run(&["message", "c1", &"é".repeat(23_450)]);
    assert!(lead.model().len() > 2);
    lead.enter("end normal");
    wait_for(|| lead.home.count("c1", "reports.confirmed") == 2);
    assert_eq!(lead.turn("go on"), ["go on"]);
    lead.chat.exit();
}

/// The message comes too late for its report, which a prompt took. That prompt's turn fails, and the empty one begins before
/// anybody has looked.
#[test]
fn a_failed_turn_counts_though_the_next_begins_at_once() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.enter("later");
    lead.work("the work", "normal");
    assert_eq!(lead.chat.line(), "LATER");
    assert!(lead.prompt("go on")[1].contains("echo: the work"));
    lead.enter("end fail");
    assert!(lead.model()[0].starts_with(WAKE));
    lead.enter("end normal");
    lead.wait_settled();
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    lead.home.run(&["message", "c1", "a word"]);
    // Nothing begins for that: this is the next that the model is asked.
    std::thread::sleep(Duration::from_secs(5));
    let asked = lead.turn("again");
    assert!(
        asked[0] == "again" && asked[1].contains("a word"),
        "{asked:?}"
    );
    lead.chat.exit();
}

/// A new `agy` may keep the texts in another way than the ends of the turns.
#[test]
fn a_report_that_nobody_can_look_for_doesnt_stay_on_its_way() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.work("the work", "normal");
    assert!(lead.model()[0].contains("echo: the work"));
    lead.enter("rename steps step_payload content");
    lead.enter("end normal");
    lead.wait_settled();
    wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
    assert_eq!(lead.home.count("c1", "reports.lost"), 1);
    // It isn't given again and again.
    assert_eq!(lead.turn("go on"), ["go on"]);
    assert_eq!(lead.turn("again"), ["again"]);
    assert_eq!(lead.home.count("c1", "reports.given"), 1);
    lead.enter("rename steps content step_payload");
    let asked = lead.model();
    assert!(
        asked[0].contains("echo: the work") && is_marked(&asked[0]),
        "{asked:?}"
    );
    assert_eq!(lead.held_up(), None);
    lead.enter("end normal");
    lead.wait_settled();
    // Nor is anything given while it can't be known whether the person has written.
    lead.enter("rename steps step_type kind");
    assert_eq!(lead.turn("once more"), ["once more"]);
    wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
    lead.enter("rename steps kind step_type");
    wait_for(|| lead.held_up() != Some(HeldUp::NotWithThisCli));
    lead.chat.exit();
}

/// Whether a turn runs may be unknown then, and is not made up.
#[test]
fn a_chat_that_cant_read_the_turns_says_so_whatever_runs() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    let takes_nothing = |lead: &Lead| {
        let live = lead.home.run(&["live"]);
        lead.held_up() == Some(HeldUp::NotWithThisCli)
            && live.contains("open, takes no reports or messages")
            && !live.contains(" idle")
            && !live.contains("running")
    };
    let takes_none_at_rest = |lead: &Lead| {
        let live = lead.home.run(&["live"]);
        live.contains(" idle") && live.contains("takes no reports or messages")
    };
    for (table, column) in [("executor_metadata", "data"), ("steps", "step_type")] {
        let hide = format!("rename {table} {column} other");
        let show = format!("rename {table} other {column}");
        // During a turn, whose end nobody may ever read.
        lead.prompt("work");
        lead.spawn("the work");
        lead.enter(&hide);
        wait_for(|| takes_nothing(&lead));
        lead.enter(&show);
        wait_for(|| lead.held_up().is_none());
        wait_for(|| !lead.home.run(&["live"]).contains("takes no"));
        lead.enter(&hide);
        lead.enter("end normal");
        wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
        lead.home.kill_daemon();
        wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
        assert!(
            !lead
                .home
                .show("c1")
                .chat_reports
                .unwrap()
                .come_by_themselves
        );
        lead.enter(&show);
        let asked = lead.model();
        assert!(asked[0].contains("echo: the work"), "{asked:?}");
        assert!(!is_marked(&asked[0]));
        lead.enter("end normal");
        lead.wait_settled();

        // At rest too, while `agy` has it open.
        wait_for(|| lead.home.run(&["live"]).contains(" idle"));
        lead.enter(&hide);
        wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
        wait_for(|| takes_none_at_rest(&lead));
        lead.home.run(&["message", "c1", "a word"]);
        assert_eq!(lead.turn("go on"), ["go on"]);
        wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
        lead.enter(&show);
        assert!(lead.model()[0].contains("a word"));
        lead.enter("end normal");
        lead.wait_settled();
        wait_for(|| lead.held_up().is_none());

        // Nor does the end of a turn that failed say that none runs now.
        lead.prompt("work");
        lead.enter("end fail");
        wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
        lead.enter(&hide);
        lead.prompt("go on");
        wait_for(|| takes_nothing(&lead));
        lead.enter("end normal");
        lead.enter(&show);
        wait_for(|| lead.held_up() != Some(HeldUp::NotWithThisCli));
        lead.turn("again");
        wait_for(|| lead.held_up().is_none());
    }
    lead.chat.exit();
}

/// Whoever goes on with the conversation has it once, whichever program was killed and when.
#[test]
fn a_report_survives_the_end_of_agy_of_its_client_and_of_the_daemon() {
    for (dies, was_taken) in [("agy", true), ("agy", false), ("client", true)] {
        let person = Person::new();
        let mut lead = Lead::new(&person);
        if !was_taken {
            lead.enter("lose");
        }
        lead.work("the work", "normal");
        assert_eq!(lead.model()[0].contains("echo: the work"), was_taken);
        if dies == "client" {
            lead.chat.next.kill().unwrap();
        }
        kill(lead.chat.tui);
        lead.chat.end();
        wait_for(|| lead.home.count("c1", "process.ended") == 1);
        let mut lead = Lead::again(&person);
        if dies == "client" {
            // It is asked what became of that, and finds it.
            wait_for(|| lead.home.count("c1", "reports.confirmed") == 1);
        }
        let asked = lead.turn("go on").concat();
        assert_eq!(asked.contains("echo: the work"), !was_taken, "{dies}");
        assert!(!is_marked(&asked));
        lead.wait_settled();
        assert_eq!(lead.home.count("c1", "reports.confirmed"), 1);
        lead.chat.exit();
    }
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.work("the work", "normal");
    lead.model();
    lead.home.kill_daemon();
    lead.enter("end normal");
    lead.wait_settled();
    lead.home.run(&["message", "c1", "a word"]);
    assert!(lead.model()[0].contains("a word"));
    lead.enter("end normal");
    // It names no spawn that is on its way.
    wait_for(|| lead.home.count("c1", "reports.confirmed") == 2);
    lead.chat.exit();
}

#[test]
fn a_report_stays_with_the_agy_conversation_that_it_is_for() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.enter("unread");
    lead.work("the work", "normal");
    lead.was_left_unread();
    lead.show("b");
    lead.wait_settled();
    assert_eq!(lead.turn("another matter").len(), 1);
    lead.show("a");
    let asked = lead.turn("go on");
    assert!(
        asked[1].contains("echo: the work") && !is_marked(&asked[1]),
        "{asked:?}"
    );
    lead.wait_settled();
    lead.chat.exit();
}

/// What was held when the last `agy` was killed comes after that turn.
#[test]
fn a_prompt_that_agy_saves_after_its_hook_brings_the_person_back() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    lead.enter("unread");
    lead.work("the work", "normal");
    lead.was_left_unread();
    kill(lead.chat.tui);
    lead.chat.end();
    let mut lead = Lead::again(&person);
    lead.enter("late go on");
    assert_eq!(lead.model(), ["go on"]);
    lead.enter("end normal");
    assert!(lead.model()[0].contains("echo: the work"));
    lead.enter("end normal");
    lead.wait_settled();
    lead.chat.exit();
}

#[cfg(unix)]
fn stop(process: u32, does: bool) {
    let signal = if does { libc::SIGSTOP } else { libc::SIGCONT };
    let done = unsafe { libc::kill(process.cast_signed(), signal) };
    assert_eq!(done, 0);
}

/// It stands still while the hook asks, as on a machine that is too busy. `agy` goes on without it, and what was there comes after that turn.
#[cfg(unix)]
#[test]
fn a_turn_that_an_agy_chats_client_missed_brings_the_person_back() {
    let person = Person::new();
    let start = |args: &[&str]| Lead {
        home: &person.home,
        chat: person.chat(args),
        asked: VecDeque::new(),
    };
    let fails = |lead: &mut Lead| {
        lead.enter("end fail");
        lead.wait_settled();
        wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    };
    // In a new chat nobody can say that this turn wasn't another's, so it waits for the next prompt and says so.
    let mut lead = start(&AGY);
    let client = lead.chat.next.id();
    stop(client, true);
    lead.enter("show a");
    lead.turn("hello");
    lead.close();
    lead.home.run(&["message", "c1", "a word"]);
    stop(client, false);
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    let asked = lead.prompt("go on");
    assert!(
        asked[0] == "go on" && asked[1].contains("a word"),
        "{asked:?}"
    );
    fails(&mut lead);

    for (number, (is_new, is_over)) in [(false, true), (false, false), (true, true)]
        .into_iter()
        .enumerate()
    {
        // From its start on, so that all of the turn is over when it looks for the first time.
        if is_new {
            lead.chat.exit();
            lead = start(&["--continue", "c1"]);
        }
        let client = lead.chat.next.id();
        stop(client, true);
        if is_new {
            lead.enter("show a");
        }
        assert_eq!(lead.prompt("go on"), ["go on"]);
        if is_over {
            lead.enter("end normal");
            lead.close();
        }
        let word = format!("the word {number}");
        lead.home.run(&["message", "c1", &word]);
        stop(client, false);
        if !is_over {
            // It gets to the call, whose hook is gone, before the turn ends.
            std::thread::sleep(Duration::from_secs(2));
            lead.enter("end normal");
        }
        let asked = lead.model();
        assert!(
            asked[0].contains(&word) && !is_marked(&asked[0]),
            "{asked:?}"
        );
        fails(&mut lead);
    }
    lead.chat.exit();
}

/// It finds so only as it is about to begin a turn, and nothing changes in the file when it can be read once more.
#[cfg(unix)]
#[test]
fn an_agy_chat_takes_reports_again_once_it_can_read_again() {
    use std::os::unix::fs::PermissionsExt;
    let person = Person::new();
    let mut lead = Lead::new(&person);
    let saved = person
        .own
        .join(".gemini/antigravity-cli/conversations/a.db");
    let allow = |mode| fs::set_permissions(&saved, fs::Permissions::from_mode(mode)).unwrap();
    wait_for(|| lead.home.run(&["live"]).contains(" idle"));
    // Nobody looks into it from time to time by then.
    std::thread::sleep(Duration::from_secs(13));
    allow(0o000);
    lead.home.run(&["message", "c1", "a word"]);
    wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
    allow(0o600);
    wait_for(|| lead.held_up() != Some(HeldUp::NotWithThisCli));
    assert!(lead.model()[0].contains("a word"));
    lead.enter("end normal");
    lead.wait_settled();
    lead.chat.exit();
}

/// It is asked for one while it stands still, so all that it knows then is from before that turn.
#[cfg(unix)]
#[test]
fn nothing_of_ours_begins_after_an_error_that_an_agy_chats_client_missed() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    let client = lead.chat.next.id();
    for is_over in [true, false] {
        wait_for(|| lead.held_up().is_none() && lead.home.run(&["live"]).contains(" idle"));
        stop(client, true);
        assert_eq!(lead.prompt("go on"), ["go on"]);
        if is_over {
            lead.enter("end fail");
            lead.close();
        }
        lead.home.run(&["message", "c1", "a word"]);
        stop(client, false);
        if !is_over {
            std::thread::sleep(Duration::from_secs(2));
            lead.enter("end fail");
        }
        wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
        // Nothing begins for that: this is the next that the model is asked.
        std::thread::sleep(Duration::from_secs(3));
        let asked = lead.turn("again");
        assert!(
            asked[0] == "again" && asked[1].contains("a word"),
            "{asked:?}"
        );
        lead.wait_settled();
    }
    lead.chat.exit();
}

/// A turn that is over in there counts, though its hook got to nobody. SQLite would make two files for whoever reads it.
#[test]
fn an_agy_chat_reads_a_closed_conversation_and_leaves_nothing_beside_it() {
    let person = Person::new();
    let saved = person.own.join(".gemini/antigravity-cli/conversations");
    let files = || {
        let files = fs::read_dir(&saved).unwrap();
        let names = files.map(|it| it.unwrap().file_name().into_string().unwrap());
        names.collect::<Vec<_>>()
    };
    let mut lead = Lead::new(&person);
    lead.prompt("work");
    lead.enter("end fail");
    lead.close();
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    lead.enter("miss");
    lead.turn("go on");
    lead.close();
    wait_for(|| lead.held_up().is_none());

    // The real one closes it 20 seconds after a turn at the soonest, and nobody looks into it by then.
    lead.turn("again");
    std::thread::sleep(Duration::from_secs(15));
    lead.close();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(files(), ["a.db"]);
    lead.chat.exit();
    assert_eq!(files(), ["a.db"]);
    // It is read before `agy` starts, which never opens it here.
    person.chat(&["--continue", "c1"]).exit();
    assert_eq!(files(), ["a.db"]);
}

/// What has taken its place can't be listened on. All else about the chat is well.
#[cfg(unix)]
#[test]
fn an_agy_chat_whose_hook_finds_nobody_takes_nothing() {
    let person = Person::new();
    let lead = Lead::new(&person);
    let hooks = person.links("c1", 1);
    let hooks = fs::read_to_string(hooks.join(".meridian-next/meridian-next-chat/hooks.json"));
    let name = hooks.unwrap().split('\'').rev().nth(1).unwrap().to_owned();
    let socket = person.home.root.path().join("s");
    let taken = socket.join(format!("{}.sock", name.replace("-c1-1", "-c1-2")));
    assert!(socket.join(format!("{name}.sock")).exists());
    lead.chat.exit();
    fs::create_dir(&taken).unwrap();
    let mut lead = Lead {
        home: &person.home,
        chat: person.chat(&["--continue", "c1"]),
        asked: VecDeque::new(),
    };
    lead.show("a");
    assert_eq!(lead.turn("go on"), ["go on"]);
    wait_for(|| lead.home.run(&["live"]).contains(" idle"));
    lead.home.run(&["message", "c1", "a word"]);
    wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
    assert_eq!(lead.turn("again"), ["again"]);
    lead.chat.exit();
}

/// Reports then go along with prompts, and whoever asks reads so.
#[test]
fn an_agy_that_nobody_can_reach_is_woken_by_nobody() {
    let person = Person::new();
    let mut command = person.command(&AGY);
    command.env("FAKE_UNREACHABLE", "1");
    let mut lead = Lead::with(&person, command);
    lead.work("the work", "normal");
    wait_for(|| lead.held_up() == Some(HeldUp::OnlyWithPrompts));
    let live = lead.home.run(&["live"]);
    assert!(live.contains("only with its person's prompts"), "{live}");
    assert!(lead.turn("go on")[1].contains("echo: the work"));
    lead.wait_settled();
    lead.chat.exit();
}

/// All that is in this directory.
#[cfg(target_os = "linux")]
fn texts(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut texts = Vec::new();
    let mut directories = vec![directory.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file()
                && let Ok(text) = fs::read(entry.path())
            {
                texts.push((entry.path(), text));
            }
        }
    }
    texts
}

/// What opens `agy`'s server is known to nobody but that and the program that started it.
#[cfg(target_os = "linux")]
#[test]
fn the_token_of_an_agy_is_written_nowhere() {
    let variable = |process: u32, name: &str| {
        let all = fs::read(format!("/proc/{process}/environ")).unwrap();
        let all = text(&all);
        let named = all
            .split('\0')
            .find_map(|it| it.strip_prefix(name)?.strip_prefix('='));
        named.map(str::to_owned)
    };
    const TOKEN: &str = "ANTIGRAVITY_SERVER_CSRF_TOKEN";
    let person = Person::new();
    let mut command = person.command(&AGY);
    for name in [TOKEN, "ANTIGRAVITY_CSRF_TOKEN", "ANTIGRAVITY_LS_ADDRESS"] {
        command.env(name, "of-another-agy");
    }
    let mut lead = Lead::with(&person, command);
    let tui = lead.chat.tui;
    let token = variable(tui, TOKEN).unwrap();
    assert!(meridian::transport::is_random_id(&token), "{token}");
    for name in ["ANTIGRAVITY_CSRF_TOKEN", "ANTIGRAVITY_LS_ADDRESS"] {
        assert_eq!(variable(tui, name), None, "{name}");
    }
    lead.work("the work", "normal");
    lead.model();
    lead.enter("end normal");
    lead.wait_settled();
    assert!(!lead.chat.given.contains(&token));
    let arguments = fs::read(format!("/proc/{}/cmdline", lead.chat.next.id())).unwrap();
    assert!(!text(&arguments).contains(&token));
    assert_eq!(variable(lead.home.daemon(), TOKEN), None);
    let home = lead.home;
    lead.chat.exit();
    for directory in [home.root.path(), home.work.path()] {
        for (path, saved) in texts(directory) {
            for secret in [token.as_str(), "of-another-agy"] {
                let has = saved
                    .windows(secret.len())
                    .any(|it| it == secret.as_bytes());
                assert!(!has, "{secret} in {}", path.display());
            }
        }
    }
    // Each launch has its own.
    let again = person.chat(&["--continue", "c1"]);
    assert_ne!(variable(again.tui, TOKEN), Some(token));
    again.exit();
}

/// It gets at most what is there for that conversation, and that isn't said to have arrived.
#[test]
fn whoever_asks_in_the_place_of_agys_hook_gets_no_report_out_of_the_way() {
    let person = Person::new();
    let mut lead = Lead::new(&person);
    let hooks = person.links("c1", 1);
    let hooks = hooks.join(".meridian-next/meridian-next-chat/hooks.json");
    let hooks: Value = serde_json::from_slice(&fs::read(hooks).unwrap()).unwrap();
    let hook = hooks["meridian-next-chat"]["PreInvocation"][0]["command"].as_str();
    let chat = hook.unwrap().rsplit(' ').next().unwrap();
    let chat = chat.trim_matches(['\'', '"']);
    let ask = |conversation: &str| {
        let payload = json!({
            "conversationId": conversation, "rootConversationId": conversation, "lastUserInput": "",
        });
        let mut hook = person.command(&["hook", "agy", chat]);
        hook.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut hook = hook.spawn().unwrap();
        std::io::Write::write_all(
            &mut hook.stdin.take().unwrap(),
            payload.to_string().as_bytes(),
        )
        .unwrap();
        text(&output_of(hook).stdout)
    };
    lead.enter("unread");
    lead.work("the work", "normal");
    lead.was_left_unread();
    assert_eq!(ask("b"), "");
    assert!(ask("a").contains("echo: the work"));
    assert_eq!(ask("a"), "", "it is given once");
    let asked = lead.turn("go on").concat();
    assert!(!asked.contains("echo: the work"), "{asked}");
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    assert_eq!(lead.home.count("c1", "reports.confirmed"), 0);
    assert!(lead.turn("again")[1].contains("echo: the work"));
    lead.wait_settled();
    lead.chat.exit();
}
