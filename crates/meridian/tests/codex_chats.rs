//! What a person's Codex chat is given by its shim, with a stand-in for both halves of Codex.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::{CODEX, Codex};
use home::{Home, kill};
use meridian::wire::HeldUp;
use serde_json::{Value, json};
use spawning::wait_for;
use std::fs::OpenOptions;
use std::io::Write;

const APPROVAL: &str = "item/commandExecution/requestApproval";

struct Lead<'a> {
    home: &'a Home,
    codex: Codex,
    thread: String,
    prompts: u32,
}

impl<'a> Lead<'a> {
    fn new(home: &'a Home) -> Self {
        Self::with(home, &CODEX)
    }

    fn with(home: &'a Home, args: &[&str]) -> Self {
        let (codex, thread) = Codex::start(home, args);
        Self {
            home,
            codex,
            thread,
            prompts: 0,
        }
    }

    fn ask(&mut self, method: &str, mut params: Value) -> Value {
        params["threadId"] = json!(self.thread);
        self.codex.ask("", method, params)
    }

    fn done(&mut self, method: &str, params: Value) -> Value {
        let id = self.ask(method, params);
        self.codex.answer(&id)
    }

    /// Returns the whole answer.
    fn prompt(&mut self) -> Value {
        self.prompts += 1;
        let params = json!({ "input": [{}], "clientUserMessageId": format!("m{}", self.prompts) });
        let id = self.ask("turn/start", params);
        self.codex.reply(&id)
    }

    fn begin(&mut self) {
        let answer = self.prompt();
        assert!(!answer["result"]["turn"]["id"].is_null(), "{answer}");
    }

    fn finish(&mut self) {
        self.done("finish", json!({}));
    }

    fn turn(&mut self) {
        self.begin();
        self.finish();
    }

    /// The person's prompt has its agent start a spawn that reports this. The report is ready, and comes no sooner than the
    /// turn is told to finish.
    fn spawn(&mut self, report: &str) {
        self.begin();
        let args = ["spawn", "--bg", "--harness", "fake", "--prompt", report];
        let (said, done) = self.codex.meridian("tool", &self.thread, &args);
        assert!(done, "{said}");
        let handle = said.split_whitespace().next().unwrap();
        self.home.end(handle);
    }

    /// Of one that `is_unsaved`: Codex saves it now.
    fn save(&self) {
        let file = self.home.root.path().join(format!("{}.jsonl", self.thread));
        let unsaved = std::fs::read(file.with_extension("unsaved")).unwrap();
        let mut file = OpenOptions::new().append(true).open(file).unwrap();
        file.write_all(&unsaved).unwrap();
    }

    fn wait_unsaved(&self) {
        let file = format!("{}.unsaved", self.thread);
        wait_for(|| self.home.root.path().join(&file).exists());
    }

    /// What the thread's file has of Meridian's.
    fn given(&self) -> Vec<String> {
        let file = self.home.root.path().join(format!("{}.jsonl", self.thread));
        let text = std::fs::read_to_string(file).unwrap_or_default();
        // The last one may be half written.
        let lines = text.split_inclusive('\n').filter(|it| it.ends_with('\n'));
        let lines = lines.map(|it| serde_json::from_str(it).unwrap());
        let outputs =
            lines.filter_map(|it: Value| Some(it["payload"]["output"].as_str()?.to_owned()));
        outputs.collect()
    }

    fn wait_given(&self, count: usize) {
        wait_for(|| self.given().len() >= count);
        self.wait_settled();
    }

    fn wait_settled(&self) {
        let is_settled = || {
            let reports = self.home.show("c1").chat_reports.unwrap();
            reports.on_their_way.is_empty()
        };
        wait_for(is_settled);
    }

    fn held_up(&self) -> Option<HeldUp> {
        self.home.show("c1").chat_reports.unwrap().held_up
    }
}

fn is_marked(text: &str) -> bool {
    text.contains("may have had this report before")
}

#[test]
fn a_report_begins_a_turn_in_which_the_person_is_asked() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.spawn("the work");
    lead.finish();
    lead.wait_given(1);
    let given = lead.given();
    assert!(given[0].contains("echo: the work") && !is_marked(&given[0]));
    let id = lead.ask("ask", json!({ "method": APPROVAL }));
    let asked = lead.codex.asked();
    assert_eq!(asked["method"], APPROVAL);
    let answer = json!({ "decision": "accept" });
    let allows = json!({ "id": asked["id"], "result": answer });
    lead.codex.chat.enter(&allows.to_string());
    assert_eq!(lead.codex.answer(&id), answer);

    // A "no" from the person stops reports until their next prompt.
    let id = lead.ask("ask", json!({ "method": APPROVAL }));
    let asked = lead.codex.asked();
    assert_eq!(asked["method"], APPROVAL);
    let answer = json!({ "decision": "decline" });
    let denies = json!({ "id": asked["id"], "result": answer });
    lead.codex.chat.enter(&denies.to_string());
    assert_eq!(lead.codex.answer(&id), answer);
    lead.done("finish", json!({}));
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    lead.codex.chat.exit();
}

#[test]
fn a_codex_that_takes_less_is_given_less() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let refuse = |it: &str| json!({ "is": { "refuse": it } });
    lead.spawn("one");
    lead.done("next", refuse("failed to submit turn input: EmptyInput"));
    lead.finish();
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    assert_eq!(lead.given().len(), 0);
    lead.turn();
    lead.wait_given(1);
    assert!(!is_marked(&lead.given()[0]));

    lead.spawn("two");
    lead.done("next", refuse("Invalid request: unknown field `name`"));
    // Joins the turn, and the report goes along.
    lead.turn();
    wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
    lead.turn();
    assert_eq!(lead.given().len(), 1);
    let ready = home.show("c1").chat_reports.unwrap().ready;
    assert_eq!(ready.len(), 1, "it can still be read");
    lead.codex.chat.exit();
}

/// Whoever has the conversation next has it once, or once more with a mark if the model may have read it.
#[test]
fn a_report_survives_the_end_of_the_server_and_of_the_shim() {
    for (dies, was_saved, comes_again) in [
        ("before", 0, Some(false)),
        ("shown", 0, Some(true)),
        ("saved", 1, None),
        ("shim", 1, None),
    ] {
        let home = Home::new();
        let mut lead = Lead::new(&home);
        let next = match dies {
            "shim" => json!({ "is_unsaved": true }),
            _ => json!({ "die": dies }),
        };
        lead.spawn("the work");
        lead.done("next", json!({ "is": next }));
        lead.finish();
        if dies == "shim" {
            lead.wait_unsaved();
            kill(home.shim("c1"));
        }
        wait_for(|| home.count("c1", "server.ended") == 1);
        if dies == "shim" {
            // The last that the server did. A shim that is still there would find it.
            lead.save();
        }
        lead.codex.chat.enter("exit 0");
        lead.codex.chat.end();
        wait_for(|| home.count("c1", "process.ended") == 1);
        assert_eq!(lead.given().len(), was_saved, "{dies}");
        let was_lost = dies != "saved";
        assert_eq!(home.count("c1", "reports.lost") == 1, was_lost, "{dies}");

        let mut lead = Lead::with(&home, &["--continue", "c1"]);
        lead.wait_settled();
        lead.turn();
        let count = was_saved + usize::from(comes_again.is_some());
        lead.wait_given(count);
        assert_eq!(lead.given().len(), count, "{dies}");
        if let Some(marked) = comes_again {
            assert_eq!(is_marked(&lead.given()[0]), marked, "{dies}");
        }
        lead.codex.chat.exit();
    }
}

#[test]
fn what_the_shim_learned_without_a_daemon_it_tells_the_next_one() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.spawn("the work");
    lead.done("next", json!({ "is": { "is_unsaved": true } }));
    lead.finish();
    lead.wait_unsaved();
    home.kill_daemon();
    lead.save();
    lead.finish();
    lead.wait_settled();
    wait_for(|| lead.held_up().is_none());
    lead.turn();
    assert_eq!(lead.given().len(), 1);
    lead.codex.chat.exit();
}
