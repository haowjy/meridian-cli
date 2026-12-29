//! The client of a chat whose CLI has a server does the same as `chat.ts`, which is inside the others: with the cases beside
//! that file, and with those that `cargo xtask check-clients` makes up.

use meridian::shim::chat::{Act, Chat};
use meridian::wire::{AsksPerson, ChatAnswer, ChatWord, Fate, HeldUp};
use serde_json::{Value, json};

const CASES: &str = include_str!("../../meridian-engine/clients/cases.json");

struct Played {
    chat: Chat,
    now_ms: u64,
    shown: String,
    ids: Vec<String>,
    seen: Vec<Value>,
}

impl Played {
    /// One thing that happens, and all that follows from it at once.
    fn step(&mut self, step: &Value) {
        let text = |at: usize| step[at].as_str().unwrap_or_default().to_owned();
        let last = |back: usize| {
            let at = self.ids.len().checked_sub(back);
            at.map_or("none".to_owned(), |at| self.ids[at].clone())
        };
        let here = |at: usize| step[at].as_str().unwrap_or(&self.shown).to_owned();
        let chat = &mut self.chat;
        match step[0].as_str().unwrap() {
            "pass" => return self.pass(step[1].as_u64().unwrap()),
            "connected" => chat.connected(),
            "disconnected" => chat.disconnected(),
            "turn_began" => chat.turn_began(&here(1)),
            "wrote" => chat.wrote(&here(1)),
            "waits" => chat.waits(&here(1)),
            "turn_ended" => {
                let is_by_itself = step[1].as_bool().unwrap();
                chat.turn_ended(here(3), is_by_itself, step[2].as_u64());
            }
            "switched" => {
                self.shown = text(1);
                chat.switched(text(1));
            }
            "prompt" => chat.prompt(self.shown.clone()),
            "offer" => chat.hear(ChatAnswer::Offer {
                to: last(if step[1] == "last" { 1 } else { 2 }),
                offer: text(2),
                text: "a report".to_owned(),
                shown: None,
            }),
            "nothing" => chat.hear(ChatAnswer::Nothing { to: last(1) }),
            "ask" => chat.hear(ChatAnswer::Ask {
                native_id: self.shown.clone(),
                offers: vec![text(1)],
                yours: false,
            }),
            "settled" => chat.hear(ChatAnswer::Settled { offer: text(1) }),
            "settle" => chat.settle(
                text(1),
                match step[2].as_str().unwrap() {
                    "arrived" => Fate::Arrived,
                    "not_arrived" => Fate::NotArrived,
                    _ => Fate::Unknown,
                },
            ),
            "permissions" => chat.hear(ChatAnswer::Permissions {
                native_id: Some(text(1)),
                open: vec![AsksPerson {
                    spawn: text(2),
                    tool: String::new(),
                    detail: String::new(),
                    answer: String::new(),
                    until_ms: 0,
                }],
                others: 0,
            }),
            "refused" => chat.hear(ChatAnswer::Refused {
                message: String::new(),
            }),
            other => panic!("{other}"),
        }
        self.act();
    }

    fn pass(&mut self, ms: u64) {
        let until = self.now_ms + ms;
        while self.now_ms < until {
            self.now_ms = until.min(self.now_ms + 50);
            self.chat.tick(self.now_ms);
            self.act();
        }
    }

    fn act(&mut self) {
        loop {
            let acts = self.chat.acts();
            if acts.is_empty() {
                return;
            }
            for act in acts {
                self.note(act);
            }
        }
    }

    fn note(&mut self, act: Act) {
        let mut what = match act {
            Act::Start(given) => vec![json!("starts"), json!(given.offer)],
            Act::LetGo(given) => {
                let offer = given.map(|it| json!(it.offer));
                std::iter::once(json!("goes")).chain(offer).collect()
            }
            Act::Find { offer, .. } => {
                let fate = match offer.as_str() {
                    "there" => Fate::Arrived,
                    _ => Fate::Unknown,
                };
                return self.chat.settle(offer, fate);
            }
            Act::Show { open, .. } => match open.first() {
                Some(first) => vec![json!("shows"), json!(first.spawn)],
                None => return,
            },
            Act::End => return,
            Act::Say(word) => self.said(&word),
        };
        what.insert(0, json!(self.now_ms));
        self.seen.push(Value::Array(what));
    }

    fn said(&mut self, word: &ChatWord) -> Vec<Value> {
        let word = json!(word);
        let mut what = vec![word["say"].clone(), word["offer"].clone()];
        if let Some(id) = word["id"].as_str() {
            self.ids.push(id.to_owned());
            what.push(json!(self.ids.len()));
        }
        what.extend(["native_id", "since_ms", "context_tokens"].map(|it| word[it].clone()));
        what.retain(|it| !it.is_null());
        what
    }
}

/// What is said and done at the same moment has no order that anybody could tell. The numbers of the words show theirs.
fn in_order(mut seen: Vec<Value>) -> Vec<Value> {
    seen.sort_by_key(|it| (it[0].as_u64(), it.to_string()));
    seen
}

fn play_all(cases: &str) {
    let cases: Value = serde_json::from_str(cases).unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let mut played = Played {
            chat: Chat::new("copy".to_owned()),
            now_ms: 0,
            shown: "A".to_owned(),
            ids: Vec::new(),
            seen: Vec::new(),
        };
        played.chat.switched("A".to_owned());
        for step in case["do"].as_array().unwrap() {
            played.step(step);
        }
        let (name, steps) = (&case["name"], &case["do"]);
        let is = case["is"].as_array().unwrap().clone();
        assert_eq!(in_order(played.seen), in_order(is), "{name}: {steps}");
    }
}

/// It isn't among the cases, as `chat.ts` can't come into it: a plugin is told of turns by its CLI, and has the text put in by it.
#[test]
fn once_the_cli_takes_nothing_no_prompt_waits_for_an_offer() {
    let mut chat = Chat::new("copy".to_owned());
    chat.switched("A".to_owned());
    chat.connected();
    chat.prompt("A".to_owned());
    chat.acts();
    chat.lacks("A", Some(HeldUp::NotWithThisCli));
    let acts = chat.acts();
    let is_told = matches!(
        acts[..],
        [
            Act::Say(ChatWord::Waits { only_why: true, .. }),
            Act::LetGo(None)
        ]
    );
    assert!(is_told, "{acts:?}");
    chat.prompt("A".to_owned());
    let acts = chat.acts();
    let [Act::LetGo(None), Act::Say(ChatWord::Prompt { id, .. })] = &acts[..] else {
        panic!("{acts:?}");
    };
    chat.hear(ChatAnswer::Offer {
        to: id.clone(),
        offer: "one".to_owned(),
        text: "a report".to_owned(),
        shown: None,
    });
    let acts = chat.acts();
    let is_refused =
        matches!(&acts[..], [Act::Say(ChatWord::NotArrived { offer })] if offer == "one");
    assert!(is_refused, "{acts:?}");
}

#[test]
fn it_does_what_the_client_inside_other_clis_does() {
    play_all(CASES);
    if let Some(made_up) = std::env::var_os("MERIDIAN_CHAT_CASES") {
        play_all(&std::fs::read_to_string(made_up).unwrap());
    }
}
