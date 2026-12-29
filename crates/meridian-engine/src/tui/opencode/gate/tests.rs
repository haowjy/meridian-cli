use super::*;

const HERE: &str = "ses_here";

fn free() -> Room {
    Room::by_active(HERE, Said::Done(&json!({})))
}

/// Every order of what the person sends and what Meridian does, three requests and two offers deep. The first and the last of
/// the requests are prompts.
#[test]
fn the_persons_requests_pass_in_order_and_no_turn_of_ours_begins_beside_them() {
    #[derive(Debug, Clone, Default)]
    struct World {
        gate: Gate,
        steps: Vec<String>,
        came: u64,
        /// Those with OpenCode, in the order in which they got there.
        sent: Vec<u64>,
        answered: Vec<u64>,
        open: Vec<u64>,
        /// Of each, those that were still here as it came.
        after: Vec<Vec<u64>>,
        given: usize,
        /// The offer that is on its way, whether it was sent, and the prompt that it goes along with.
        ours: Option<(String, bool, Option<u64>)>,
    }
    let mut open = vec![World::default()];
    let mut seen = 0;
    while let Some(world) = open.pop() {
        seen += 1;
        let at_opencode = world.sent.iter().any(|it| !world.answered.contains(it));
        let is_begun_by_us = matches!(&world.ours, Some((_, true, None)));
        assert_eq!(world.gate.is_shut(), is_begun_by_us, "{world:?}");
        assert!(!(is_begun_by_us && at_opencode), "{world:?}");
        assert!(world.sent.is_sorted(), "{world:?}");
        let mut then = |step: String, change: &dyn Fn(&mut World)| {
            let mut next = world.clone();
            next.steps.push(step);
            change(&mut next);
            open.push(next);
        };
        if world.came < 3 {
            then("came".into(), &|it| {
                let is_here = |of: &u64| !it.sent.contains(of) && !it.answered.contains(of);
                it.after.push((1..=it.came).filter(is_here).collect());
                let begins_a_turn = it.came != 1;
                it.came = it.gate.came(begins_a_turn);
            });
        }
        for number in 1..=world.came {
            let is_sent = world.sent.contains(&number);
            let is_answered = world.answered.contains(&number);
            let is_held = world.gate.is_held(number);
            assert!(!is_held || number == world.came, "{world:?}");
            // At its deadline it goes on in any case, but for what goes before it and a turn of ours.
            let after = &world.after[usize::try_from(number).unwrap() - 1];
            let is_first = after
                .iter()
                .all(|it| world.sent.contains(it) || world.answered.contains(it));
            let is_free = after
                .iter()
                .all(|it| world.answered.contains(it) || (*it == 2 && world.sent.contains(it)));
            let may = [false, true].map(|is_late| world.gate.may_pass(number, is_late));
            if !is_answered {
                let is_open = !world.gate.is_shut();
                assert_eq!(may, [is_open && is_free, is_open && is_first], "{world:?}");
            }
            if !is_sent && !is_answered && may[1] {
                match is_held {
                    true => then(format!("let go {number}"), &|it| it.gate.let_go(number)),
                    false => then(format!("send {number}"), &|it| {
                        it.gate.sent(number);
                        it.sent.push(number);
                    }),
                }
                if !is_held && number != 2 && world.came == number {
                    then(format!("hold {number}"), &|it| it.gate.hold(number));
                }
            }
            // Also one that never got to OpenCode.
            if !is_answered {
                then(format!("answered {number}"), &|it| {
                    it.gate.answered(number);
                    it.answered.push(number);
                });
            }
            if is_sent && !is_answered && !world.open.contains(&number) {
                then(format!("open {number}"), &|it| {
                    it.gate.leave_open(number);
                    it.open.push(number);
                });
            }
        }
        match &world.ours {
            None if world.given < 2 => {
                let offer = format!("o{}", world.given);
                for along in [None, Some(world.came)] {
                    let may = world.gate.clone().ask(&offer, along);
                    let is_free = match along {
                        None => (1..=world.came).all(|it| world.answered.contains(&it)),
                        Some(prompt) => world.gate.is_held(prompt),
                    };
                    assert_eq!(may, is_free, "{along:?} {world:?}");
                    if may {
                        then(format!("ask {along:?}"), &|it| {
                            assert!(it.gate.ask(&offer, along));
                            it.given += 1;
                            it.ours = Some((offer.clone(), false, along));
                        });
                    }
                }
            }
            None => {}
            Some((offer, false, along)) => {
                let may = world.gate.clone().post(offer);
                let is_held = along.is_none_or(|it| world.gate.is_held(it));
                assert!(!may || is_held, "{world:?}");
                then(format!("post {may}"), &|it| {
                    it.gate.post(offer);
                    it.ours = may.then(|| (offer.clone(), true, *along));
                });
            }
            Some((offer, true, _)) => then("over".into(), &|it| {
                it.gate.is_over(offer);
                it.ours = None;
            }),
        }
        // Long runs say nothing new.
        open.retain(|it| it.steps.len() < 12);
    }
    assert!(seen > 500, "{seen}");
}

#[test]
fn whatever_comes_after_a_held_prompt_sends_it_on_with_nothing() {
    let mut gate = Gate::default();
    let prompt = gate.came(true);
    gate.hold(prompt);
    assert!(gate.ask("a", Some(prompt)));
    let esc = gate.came(true);
    assert!(!gate.is_held(prompt) && !gate.post("a"));
    assert!(gate.may_pass(prompt, false) && !gate.may_pass(esc, true));
    gate.hold(prompt);
    assert!(!gate.is_held(prompt), "another is behind it");
    gate.sent(prompt);
    assert!(!gate.may_pass(esc, false) && gate.may_pass(esc, true));
    gate.answered(prompt);
    assert!(gate.may_pass(esc, false));
}

#[test]
fn one_that_is_given_up_lets_nobody_past_those_before_it() {
    let mut gate = Gate::default();
    let prompt = gate.came(true);
    let (given_up, last) = (gate.came(true), gate.came(true));
    gate.answered(given_up);
    assert!(!gate.may_pass(last, true));
    gate.sent(prompt);
    assert!(gate.may_pass(last, true) && !gate.may_pass(last, false));
}

#[test]
fn a_shell_command_keeps_only_turns_of_ours_away() {
    let mut gate = Gate::default();
    let shell = gate.came(false);
    gate.sent(shell);
    let next = gate.came(true);
    assert!(gate.may_pass(next, false), "it was there first anyway");
    gate.answered(next);
    gate.leave_open(shell);
    assert!(gate.has_open() && !gate.ask("a", None));
    let prompt = gate.came(true);
    assert!(gate.may_pass(prompt, false));
    gate.hold(prompt);
    assert!(gate.ask("a", Some(prompt)) && gate.post("a") && !gate.is_shut());
    gate.answered(shell);
    assert!(!gate.has_open());
}

#[test]
fn an_offer_that_was_withdrawn_says_nothing_of_the_next() {
    let mut gate = Gate::default();
    assert!(gate.ask("a", None));
    let first = gate.came(true);
    gate.answered(first);
    assert!(gate.ask("b", None));
    assert!(!gate.post("a"));
    gate.is_over("a");
    assert!(gate.post("b"));
    gate.came(true);
    gate.is_over("a");
    assert!(gate.is_shut(), "it was sent");
}

#[test]
fn what_is_in_the_way_of_a_turn_of_ours() {
    let idle = json!({ "id": HERE, "time": { "busy": 5, "idle": 6 } });
    let none = json!([]);
    let stands =
        |inbox: &Value, session: &Value| free().and_by(Said::Done(inbox), Said::Done(session));
    assert_eq!(stands(&none, &idle), Room::Free);
    assert_eq!(
        stands(&none, &json!({ "time": { "created": 1 } })),
        Room::Free
    );
    let ours = json!([{ "id": "msg_chat_c1.1" }]);
    assert_eq!(stands(&ours, &idle), Room::Free);
    let of_a_run = json!([{ "id": "msg_chat_c1.1" }, { "id": "msg_meridian_1" }]);
    assert_eq!(stands(&of_a_run, &idle), Room::Waits);
    let undone = json!({ "revert": { "messageID": "msg_1" }, "time": {} });
    assert_eq!(stands(&none, &undone), Room::Waits);
    assert_eq!(
        stands(&none, &json!({ "time": { "busy": 7, "idle": 6 } })),
        Room::Waits
    );
    assert_eq!(
        stands(&none, &json!({ "time": { "busy": 7 } })),
        Room::Waits
    );
    let running = json!({ HERE: { "type": "running" } });
    let busy = Room::by_active(HERE, Said::Done(&running));
    assert_eq!(busy, Room::Busy);
    assert_eq!(busy.and_by(Said::Unknown, Said::Unknown), Room::Busy);
}

#[test]
fn a_later_opencode_that_says_it_otherwise_is_given_nothing() {
    let page = Value::from("<!doctype html>");
    let session = json!({ "time": {} });
    assert_eq!(
        Room::by_active(HERE, Said::Done(&json!([]))),
        Room::Unreadable
    );
    assert_eq!(
        Room::by_active(HERE, Said::of(200, &page)),
        Room::Unreadable
    );
    let by = |inbox, session| free().and_by(inbox, session);
    let list = json!([]);
    assert_eq!(by(Said::Unknown, Said::Done(&session)), Room::Unreadable);
    assert_eq!(by(Said::Done(&list), Said::NotThere), Room::Unreadable);
    assert_eq!(
        by(Said::Done(&list), Said::Done(&json!({}))),
        Room::Unreadable
    );
}

#[test]
fn only_an_answer_that_names_the_offer_proves_it() {
    let saved = json!({ "data": { "id": "msg_chat_c1.1" } });
    assert_eq!(posted("c1.1", Some((200, &saved))), Posted::Arrived);
    assert_eq!(posted("c1.2", Some((200, &saved))), Posted::Unclear);
    let page = Value::from("<!doctype html>");
    assert_eq!(posted("c1.1", Some((200, &page))), Posted::Unclear);
    assert_eq!(posted("c1.1", Some((409, &Value::Null))), Posted::Refused);
    assert_eq!(posted("c1.1", Some((408, &Value::Null))), Posted::Unclear);
    assert_eq!(posted("c1.1", Some((500, &Value::Null))), Posted::Unclear);
    assert_eq!(posted("c1.1", None), Posted::Unclear);
}

#[test]
fn an_offer_is_in_the_inbox_or_among_the_messages() {
    let inbox = json!([{ "id": "msg_1" }, { "id": "msg_chat_c1.1" }]);
    assert!(is_there("c1.1", Said::Done(&inbox), Said::NotThere));
    assert!(!is_there("c1.2", Said::Done(&inbox), Said::NotThere));
    let message = json!({ "id": "msg_chat_c1.2", "type": "synthetic" });
    assert!(is_there("c1.2", Said::Unknown, Said::Done(&message)));
}
