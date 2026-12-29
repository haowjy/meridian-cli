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
use std::path::PathBuf;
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

    /// The directory that this chat's process had in the place of `~/.gemini`.
    fn links(&self, handle: &str, process: u32) -> PathBuf {
        let thread = self.home.journal(handle);
        let thread = thread.parent().unwrap();
        thread.join("procs").join(format!("{process}.links"))
    }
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
    // Nobody ever ran it: what it saves at its first start has to last.
    person.chat(&AGY).exit();
    assert!(person.own.join(".gemini/config/projects").is_dir());
    assert!(person.files().is_empty());

    person.save("settings.json", "top");
    person.save(
        "config/config.json",
        r#"{"plugins":{"theirs":{"enabled":false}}}"#,
    );
    person.save("config/plugins/theirs/plugin.json", r#"{"name":"theirs"}"#);
    person.save(
        "config/plugins/meridian/plugin.json",
        r#"{"name":"meridian"}"#,
    );
    let allow = json!({ "permissions": { "allow": ["command(echo)"], "deny": ["command(rm)"] } });
    person.save("antigravity-cli/settings.json", &allow.to_string());
    let before = person.files();

    let mut command = person.command(&AGY);
    let mut chat = Chat::start_with({
        command.stderr(Stdio::piped());
        command
    });
    let ours = "mcp(meridian-next_meridian/*)";
    assert_eq!(allowed(&chat), json!(["command(echo)", ours]));
    let links = person.links("c2", 1);
    let through = |path: &str| fs::read_to_string(links.join(path)).unwrap();
    assert_eq!(through("settings.json"), "top");
    assert!(through("config/plugins/theirs/plugin.json").contains("theirs"));
    // What agy writes there by itself is nothing to speak of, and this is.
    chat.enter(
        r#"save config.json {"plugins":{"theirs":{"enabled":true},"swarm":{"enabled":true}}}"#,
    );
    assert_eq!(chat.line(), "saved");
    // What is saved through a link is theirs.
    fs::write(links.join("antigravity-cli/history"), "kept").unwrap();
    // Uninstalling a plugin takes the link away, which the person has to be told too.
    fs::remove_dir_all(links.join("config/plugins/theirs")).unwrap();
    chat.enter("exit 0");
    let mut chat = chat.next;
    let mut said = String::new();
    let mut stderr = chat.stderr.take().unwrap();
    std::io::Read::read_to_string(&mut stderr, &mut said).unwrap();
    assert!(chat.wait().unwrap().success());
    assert!(said.contains("counted for this chat alone"), "{said}");
    assert!(said.contains("config.json and"), "{said}");
    assert!(said.contains("theirs. To keep it"), "{said}");
    fs::remove_file(person.own.join(".gemini/antigravity-cli/history")).unwrap();
    assert_eq!(person.files(), before);

    // Whoever clears it away deletes nothing of theirs.
    fs::remove_dir_all(links).unwrap();
    assert_eq!(person.files(), before);

    person.save("config/plugins/meridian-next/plugin.json", "{}");
    let refused = person.refusal(&AGY);
    assert!(refused.contains("needs that name"), "{refused}");
    assert!(!person.links("c3", 1).exists(), "it was made all the same");
}

#[test]
fn what_a_person_gives_agy_themselves_counts_too() {
    let person = Person::new();
    let saved = json!({ "permissions": { "allow": ["command(saved)"] } });
    person.save("antigravity-cli/settings.json", &saved.to_string());
    let start = |arg: &str| person.chat(&[&AGY[..], &["--arg", arg]].concat());
    let ours = "mcp(meridian-next_meridian/*)";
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
