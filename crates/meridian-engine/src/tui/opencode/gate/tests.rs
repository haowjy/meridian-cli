use super::*;

const HERE: &str = "ses_here";

fn free() -> Room {
    Room::by_active(HERE, Said::Done(&json!({})))
}

/// Every order of what the person sends and what Meridian does, three requests and two offers deep. Never are both on their
/// way, a request is held only while an offer is, and the gate is as new once all is answered.
#[test]
fn the_two_are_never_on_their_way_together() {
    /// `theirs`: whether each has been passed on. `ours`: the offer, and whether it was sent.
    #[derive(Debug, Clone, Default)]
    struct World {
        steps: Vec<&'static str>,
        theirs: Vec<bool>,
        ours: Option<bool>,
        came: usize,
        given: usize,
    }
    fn replay(world: &World) -> Gate {
        let mut gate = Gate::default();
        let mut given = 0;
        for step in &world.steps {
            let offer = |given: usize| format!("o{given}");
            match *step {
                "came" => gate.came(),
                "answered" => gate.answered(),
                "ask" => {
                    given += 1;
                    assert!(gate.ask(&offer(given), false));
                }
                "post" => assert!(gate.post(&offer(given))),
                "late" => assert!(!gate.post(&offer(given))),
                "over" => gate.is_over(&offer(given)),
                _ => {}
            }
        }
        gate
    }
    let mut open = vec![World::default()];
    let mut seen = 0;
    while let Some(world) = open.pop() {
        seen += 1;
        let gate = replay(&world);
        assert_eq!(gate.is_shut(), world.ours == Some(true), "{world:?}");
        assert!(
            world.ours != Some(true) || !world.theirs.contains(&true),
            "{world:?}"
        );
        if world.theirs.is_empty() && world.ours.is_none() {
            assert!(replay(&world).ask("new", false), "{world:?}");
        }
        let mut then = |step: &'static str, change: &dyn Fn(&mut World)| {
            let mut next = world.clone();
            next.steps.push(step);
            change(&mut next);
            open.push(next);
        };
        if world.came < 3 {
            then("came", &|it| {
                it.came += 1;
                it.theirs.push(false);
            });
        }
        if let Some(at) = world.theirs.iter().position(|is_passed| !is_passed)
            && !gate.is_shut()
        {
            then("pass", &|it| it.theirs[at] = true);
        }
        if let Some(at) = world.theirs.iter().position(|is_passed| *is_passed) {
            then("answered", &|it| {
                it.theirs.remove(at);
            });
        }
        match world.ours {
            None if world.given < 2 => {
                if replay(&world).ask("probe", false) {
                    then("ask", &|it| {
                        it.given += 1;
                        it.ours = Some(false);
                    });
                }
            }
            None => {}
            Some(false) => {
                let may = replay(&world).post(&format!("o{}", world.given));
                then(if may { "post" } else { "late" }, &|it| {
                    it.ours = may.then_some(true);
                });
            }
            Some(true) => then("over", &|it| it.ours = None),
        }
    }
    assert!(seen > 500, "{seen}");
}

#[test]
fn with_a_prompt_goes_what_that_one_was_to_take_and_nothing_else() {
    let mut gate = Gate::default();
    gate.came();
    assert!(!gate.ask("a", false));
    assert!(gate.ask("a", true) && gate.post("a") && gate.is_shut());
    gate.is_over("a");
    gate.came();
    assert!(!gate.ask("b", true), "another request is there");
    gate.answered();
    assert!(gate.ask("b", true));
    gate.came();
    assert!(!gate.post("b"), "another came meanwhile");
}

#[test]
fn an_offer_that_was_withdrawn_says_nothing_of_the_next() {
    let mut gate = Gate::default();
    assert!(gate.ask("a", false));
    gate.came();
    gate.answered();
    assert!(gate.ask("b", false));
    assert!(!gate.post("a"));
    gate.is_over("a");
    assert!(gate.post("b"));
    gate.came();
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
