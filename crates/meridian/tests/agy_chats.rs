//! A person's Antigravity, with a stand-in for it: whose conversation is whose, and what a chat leaves of itself among the
//! person's files. `live_agy_chat.rs` asks the real one.

#[path = "support/chats.rs"]
mod chats;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;

use chats::Chat;
use home::{Home, text};
use meridian::wire::HeldUp;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
        let output = self.command(args).output().unwrap();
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
    let mut chat = chat.next;
    let mut said = String::new();
    let mut stderr = chat.stderr.take().unwrap();
    std::io::Read::read_to_string(&mut stderr, &mut said).unwrap();
    assert!(chat.wait().unwrap().success());
    said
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
    // Until agy's chats can be given something, it says so.
    home.wait_until("c2", |it| {
        let reports = it.chat_reports.as_ref();
        reports.is_some_and(|it| it.held_up == Some(HeldUp::NotWithThisCli))
    });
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
    chat.enter("show a");
    home.wait_until("c1", |it| it.moved_to.is_none());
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
    let refused = text(&command.output().unwrap().stderr);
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
