use super::*;

const HERE: &str = "here";
/// The turns that have ended, each in its steps.
const LAST: Mark = Mark { turn: 3, step: 9 };
const NEXT: Mark = Mark { turn: 4, step: 19 };
const THEN: Mark = Mark { turn: 5, step: 29 };
/// The last turn ended by itself. A prompt of the person's behind it is in the step 10, and in the turn after that in 20.
const QUIET: [(Mark, End); 1] = [(LAST, End::Finished)];
const STOPPED_BEFORE: [(Mark, End); 1] = [(LAST, End::Stopped)];

fn call(typed: &str) -> Call {
    let payload = json!({
        "conversationId": HERE, "rootConversationId": HERE, "lastUserInput": typed,
    });
    read_call(&payload).unwrap()
}

fn gift(offer: &str) -> Gift {
    Gift {
        offer: offer.into(),
        native_id: HERE.into(),
        text: format!("a report\n[meridian:{offer}]"),
    }
}

/// In [`HERE`], which can be read.
fn talk() -> Talk {
    let mut talk = Talk::default();
    talk.show(HERE, true);
    assert_eq!(news(&mut talk), ["shown"]);
    talk
}

/// In a word each, without that it can be read.
fn news(talk: &mut Talk) -> Vec<String> {
    let words = talk.news().into_iter().filter_map(|it| {
        let (native_id, word) = match it {
            News::IsUnreadable { is_so: false, .. } => return None,
            News::Settled { offer, fate } => return Some(format!("{offer} {fate:?}")),
            News::Shown { native_id } => (native_id, "shown"),
            News::Began { native_id } => (native_id, "began"),
            News::Wrote { native_id } => (native_id, "wrote"),
            News::Ended {
                native_id,
                is_by_itself,
            } => (native_id, if is_by_itself { "ended" } else { "failed" }),
            News::Waits { native_id } => (native_id, "waits"),
            News::IsUnreadable { native_id, .. } => (native_id, "unreadable"),
        };
        Some(match native_id == HERE {
            true => word.to_owned(),
            false => format!("{native_id} {word}"),
        })
    });
    words.collect()
}

fn given(answer: Answer) -> String {
    match answer {
        Answer::Give(texts) => texts.concat(),
        other => panic!("{other:?}"),
    }
}

fn seen(look: &Look, ended: &[(Mark, End)], prompts: &[i64], saved: Saved) -> Seen {
    Seen {
        ended: Some(ended.to_vec()),
        prompts: Some(prompts.to_vec()),
        offers: Some(look.offers.iter().map(|_| saved).collect()),
    }
}

/// What the hook is answered. Of what is still open nothing is saved.
fn hook(talk: &mut Talk, typed: &str, ended: &[(Mark, End)], prompts: &[i64]) -> Answer {
    let look = talk.look(HERE);
    let seen = seen(&look, ended, prompts, Saved::No);
    talk.called(&call(typed), &look, &seen)
}

/// Whoever looks from time to time, with the same of each offer.
fn looks(talk: &mut Talk, ended: &[(Mark, End)], prompts: &[i64], saved: Saved) -> Vec<String> {
    for look in talk.looks() {
        talk.saw(&look, &seen(&look, ended, prompts, saved), false);
    }
    news(talk)
}

#[test]
fn what_is_held_goes_into_the_turn_that_the_message_begins() {
    let mut talk = talk();
    talk.hold(gift("o"));
    assert!(talk.holds("o") && news(&mut talk).is_empty());
    let text = given(hook(&mut talk, "earlier", &QUIET, &[]));
    assert_eq!(text, "a report\n[meridian:o]");
    assert!(!talk.holds("o"));
    assert_eq!(news(&mut talk), ["began"]);
    // It didn't come too late.
    talk.give_up("o");
    assert!(looks(&mut talk, &QUIET, &[], Saved::No).is_empty());
    assert!(looks(&mut talk, &QUIET, &[], Saved::Yes).is_empty());
    assert_eq!(
        looks(&mut talk, &QUIET, &[], Saved::Answered),
        ["o Arrived"]
    );
    let ended = [QUIET[0], (NEXT, End::Finished)];
    assert_eq!(looks(&mut talk, &ended, &[], Saved::Answered), ["ended"]);
}

#[test]
fn after_an_esc_it_says_that_the_work_stays_stopped() {
    let says_so = |talk: &mut Talk, ended, prompts| {
        talk.hold(gift("o"));
        given(hook(talk, "", ended, prompts)).contains("pressed Esc")
    };
    assert!(says_so(&mut talk(), &STOPPED_BEFORE, &[]));
    assert!(!says_so(&mut talk(), &QUIET, &[]));
    let shorter = [STOPPED_BEFORE[0], (NEXT, End::Compacted)];
    assert!(says_so(&mut talk(), &shorter, &[]));
    // The person has gone on since, or the turn runs already.
    assert!(!says_so(&mut talk(), &STOPPED_BEFORE, &[10]));
    let mut talk = talk();
    hook(&mut talk, "", &STOPPED_BEFORE, &[]);
    assert!(!says_so(&mut talk, &STOPPED_BEFORE, &[]));
}

#[test]
fn a_persons_prompt_asks_for_what_goes_along() {
    let mut talk = talk();
    assert_eq!(hook(&mut talk, "hello", &QUIET, &[10]), Answer::Ask(LAST));
    assert_eq!(news(&mut talk), ["began", "wrote"]);
    assert!(given(talk.along(gift("o"), LAST)).contains("a report"));
    // Nothing more with the calls after it.
    assert_eq!(hook(&mut talk, "hello", &QUIET, &[10]), Answer::Nothing);
    news(&mut talk);
    let ended = [QUIET[0], (NEXT, End::Stopped)];
    assert_eq!(
        looks(&mut talk, &ended, &[10], Saved::Yes),
        ["wrote", "ended", "o Arrived"]
    );

    // The person was first, so theirs is the turn that takes what was held.
    talk.hold(gift("p"));
    given(hook(&mut talk, "again", &ended[1..], &[20]));
    assert_eq!(news(&mut talk), ["began", "wrote"]);

    // They stopped it before the answer came, and another one may run by then.
    assert_eq!(talk.along(gift("q"), LAST), Answer::Nothing);
    let ended = [ended[1], (THEN, End::Stopped)];
    looks(&mut talk, &ended, &[20], Saved::Yes);
    assert_eq!(talk.along(gift("r"), NEXT), Answer::Nothing);
    assert_eq!(news(&mut talk), ["r NotArrived"]);
}

/// `agy` hadn't saved it yet when it asked the hook.
#[test]
fn a_prompt_that_the_hook_missed_counts_too() {
    let mut talk = talk();
    assert_eq!(hook(&mut talk, "", &QUIET, &[]), Answer::Nothing);
    news(&mut talk);
    let ended = [QUIET[0], (NEXT, End::Finished)];
    assert_eq!(
        looks(&mut talk, &ended, &[10], Saved::No),
        ["wrote", "ended"]
    );
}

/// Nobody answered it, or too late.
#[test]
fn a_turn_whose_hook_was_missed_counts_from_what_was_known_before() {
    let next = [QUIET[0], (NEXT, End::Finished)];
    let told = ["wrote", "ended"];
    let read = |ended: &[(Mark, End)]| seen(&talk().look(HERE), ended, &[], Saved::No);
    let before = |saved: &[&str], opened: Option<&str>| {
        let mut talk = Talk::new(Before {
            saved: saved.iter().map(|&it| it.to_owned()).collect(),
            opened: opened.map(|it| (it.to_owned(), read(&QUIET))),
        });
        talk.show(HERE, true);
        news(&mut talk);
        talk
    };
    // From what was saved before `agy` started with it,
    let mut talk = before(&[HERE], Some(HERE));
    assert_eq!(looks(&mut talk, &next, &[10], Saved::No), told);
    // or else from the first look on, which itself says nothing of what was before: of one that they went back to first,
    let mut talk = before(&[HERE], None);
    assert!(looks(&mut talk, &QUIET, &[], Saved::No).is_empty());
    assert_eq!(looks(&mut talk, &next, &[10], Saved::No), told);
    // or later.
    talk.show("b", true);
    talk.show(HERE, true);
    news(&mut talk);
    assert!(looks(&mut talk, &next, &[10], Saved::No).is_empty());

    // All that is in a new one counts: the first that `agy` has, whoever looks when,
    let first = [(Mark { turn: 0, step: 1 }, End::Finished)];
    for opened in [None, Some("b")] {
        let mut talk = before(&["b"], opened);
        assert_eq!(looks(&mut talk, &first, &[0], Saved::No), told);
    }
    // and a later one of which nothing was saved yet.
    talk.show("c", false);
    talk.show(HERE, false);
    news(&mut talk);
    assert_eq!(looks(&mut talk, &first, &[0], Saved::No), told);
}

/// By what was saved right before, as the hook of a turn may have been missed.
#[test]
fn a_turn_of_ours_begins_only_where_one_may() {
    let resting = || {
        let mut talk = talk();
        looks(&mut talk, &QUIET, &[], Saved::No);
        talk.hold(gift("o"));
        talk
    };
    let may = |talk: &mut Talk, ended: &[(Mark, End)], prompts: &[i64]| {
        let look = talk.look(HERE);
        let does = talk.may_begin(&look, &seen(&look, ended, prompts, Saved::No));
        assert_eq!(does, talk.holds("o"));
        (does, news(talk))
    };
    assert_eq!(may(&mut resting(), &QUIET, &[]), (true, vec![]));
    let failed = [QUIET[0], (NEXT, End::Failed)];
    let told = ["wrote", "o NotArrived", "failed"].map(str::to_owned);
    assert_eq!(may(&mut resting(), &failed, &[10]), (false, told.into()));

    let mut talk = resting();
    let told = ["o NotArrived", "began", "wrote"].map(str::to_owned);
    assert_eq!(may(&mut talk, &QUIET, &[10]), (false, told.into()));
    // Its hook comes only now.
    assert_eq!(hook(&mut talk, "hello", &QUIET, &[10]), Answer::Ask(LAST));

    let mut talk = resting();
    // Whether a turn runs is unknown then.
    let look = talk.look(HERE);
    let mut seen = seen(&look, &QUIET, &[10], Saved::No);
    seen.ended = None;
    assert!(!talk.may_begin(&look, &seen));
    assert_eq!(news(&mut talk), ["unreadable", "o NotArrived"]);
}

/// The person's prompt took what was held, and its turn failed. The message began another one behind it.
#[test]
fn every_turn_since_the_last_look_counts() {
    let taken = || {
        let mut talk = talk();
        talk.hold(gift("o"));
        given(hook(&mut talk, "hello", &QUIET, &[10]));
        assert_eq!(news(&mut talk), ["began", "wrote"]);
        talk
    };
    let failed = [QUIET[0], (NEXT, End::Failed)];
    let both = [failed[0], failed[1], (THEN, End::Finished)];

    // Somebody looks before the hook is asked,
    let mut talk = taken();
    let first = ["wrote", "failed", "o Arrived"];
    assert_eq!(looks(&mut talk, &failed, &[10], Saved::Yes), first);
    hook(&mut talk, "hello", &failed, &[]);
    assert_eq!(news(&mut talk), ["began"]);
    assert_eq!(looks(&mut talk, &both, &[], Saved::Yes), ["ended"]);

    // the hook is asked before anybody looks,
    let mut talk = taken();
    let look = talk.look(HERE);
    let answer = talk.called(
        &call("hello"),
        &look,
        &seen(&look, &failed, &[10], Saved::Yes),
    );
    assert_eq!(answer, Answer::Nothing);
    assert_eq!(news(&mut talk), ["wrote", "failed", "o Arrived", "began"]);
    assert_eq!(looks(&mut talk, &both, &[], Saved::Yes), ["ended"]);

    // or nobody does before both have ended, and the hook was lost.
    let mut talk = taken();
    let all = ["wrote", "failed", "o Arrived", "ended"];
    assert_eq!(looks(&mut talk, &both, &[10], Saved::Yes), all);

    // The next is the person's, so what `agy` didn't take has its word before that.
    let mut talk = taken();
    let ended = [QUIET[0], (NEXT, End::Finished)];
    let answer = hook(&mut talk, "again", &ended, &[10, 20]);
    assert_eq!(answer, Answer::Ask(NEXT));
    let all = ["wrote", "ended", "o NotArrived", "waits", "began", "wrote"];
    assert_eq!(news(&mut talk), all);
}

/// Two may read at the same time, and the one that has seen less comes last.
#[test]
fn what_was_read_before_changes_nothing_later() {
    let mut talk = talk();
    hook(&mut talk, "hello", &QUIET, &[10]);
    let look = talk.look(HERE);
    let ended = [QUIET[0], (NEXT, End::Failed)];
    looks(&mut talk, &ended, &[10], Saved::No);
    let earlier = seen(&look, &QUIET, &[10], Saved::No);
    talk.saw(&look, &earlier, false);
    let answer = talk.called(&call("hello"), &look, &earlier);
    assert_eq!(answer, Answer::Nothing);
    assert!(news(&mut talk).is_empty());
}

#[test]
fn nothing_is_put_before_a_summary() {
    let mut talk = talk();
    talk.hold(gift("o"));
    let typed = "/compact keep the names";
    assert_eq!(hook(&mut talk, typed, &QUIET, &[10]), Answer::Nothing);
    assert!(talk.holds("o"));
    // The message that came meanwhile begins a turn after it, and what they typed last is still that.
    let ended = [QUIET[0], (NEXT, End::Compacted)];
    given(hook(&mut talk, typed, &ended, &[10]));
}

#[test]
fn what_became_of_it_is_what_was_saved() {
    use End::{Failed, Finished};
    let rules = [
        (None, Some(Saved::Compacted), false, vec!["o Unknown"]),
        (
            Some(Finished),
            Some(Saved::Yes),
            false,
            vec!["ended", "o Arrived"],
        ),
        // The hook was too slow, or somebody else took it. It would be the same again.
        (
            Some(Finished),
            Some(Saved::No),
            false,
            vec!["ended", "o NotArrived", "waits"],
        ),
        (
            Some(Failed),
            Some(Saved::Yes),
            false,
            vec!["failed", "o Arrived"],
        ),
        // Nobody can look for it.
        (None, None, false, vec!["unreadable"]),
        (
            Some(Finished),
            None,
            false,
            vec!["ended", "o Unknown", "unreadable"],
        ),
        // `agy` is gone.
        (None, Some(Saved::Yes), true, vec!["o Arrived"]),
        (None, Some(Saved::No), true, vec!["o NotArrived", "waits"]),
        (None, None, true, vec!["o Unknown", "unreadable"]),
    ];
    for (end, saved, is_over, expected) in rules {
        let mut talk = talk();
        talk.hold(gift("o"));
        given(hook(&mut talk, "", &QUIET, &[]));
        news(&mut talk);
        let ended: Vec<_> = QUIET.into_iter().chain(end.map(|it| (NEXT, it))).collect();
        for look in talk.looks() {
            let mut seen = seen(&look, &ended, &[], Saved::No);
            seen.offers = saved.map(|it| vec![it]);
            talk.saw(&look, &seen, is_over);
        }
        assert_eq!(news(&mut talk), expected, "{end:?} {saved:?} {is_over}");
    }
}

/// Until all can be read again, whatever it is, nothing is given, and somebody looks whether it can.
#[test]
fn what_cant_be_read_is_said_until_it_can() {
    let without: [fn(&mut Seen); 3] = [
        |it| it.ended = None,
        |it| it.prompts = None,
        |it| it.offers = None,
    ];
    for take_away in without {
        let mut talk = talk();
        talk.hold(gift("o"));
        let look = talk.look(HERE);
        let whole = seen(&look, &QUIET, &[10], Saved::No);
        let mut seen = whole.clone();
        take_away(&mut seen);
        assert_eq!(talk.called(&call(""), &look, &seen), Answer::Nothing);
        let news_then = news(&mut talk);
        assert_eq!(news_then[0], "unreadable");
        assert_eq!(news_then.last().unwrap(), "o NotArrived");
        let look = talk.looks().remove(0);
        talk.saw(&look, &seen, false);
        assert!(
            !news(&mut talk).contains(&"unreadable".to_owned()),
            "once is enough"
        );
        talk.saw(&look, &whole, false);
        let can_be_read = News::IsUnreadable {
            native_id: HERE.into(),
            is_so: false,
        };
        assert!(talk.news().contains(&can_be_read));
    }
}

#[test]
fn every_way_out_settles_what_is_held() {
    let left = |step: fn(&mut Talk)| {
        let mut talk = talk();
        talk.hold(gift("o"));
        step(&mut talk);
        assert!(!talk.holds("o"));
        news(&mut talk)
    };
    assert_eq!(left(|it| it.give_up("o")), ["o NotArrived", "waits"]);
    assert_eq!(left(|it| it.show("b", true)), ["o NotArrived", "b shown"]);
    assert_eq!(left(Talk::end), ["o NotArrived"]);
    assert_eq!(
        left(|it| {
            it.called(&call(""), &it.look(HERE), &Seen::default());
        }),
        ["unreadable", "o NotArrived"]
    );
    // One at a time, and only for the one on the screen.
    let mut talk = talk();
    talk.hold(gift("o"));
    talk.hold(gift("p"));
    talk.give_up("p");
    assert_eq!(news(&mut talk), ["p NotArrived"]);
    talk.show("b", true);
    talk.hold(gift("q"));
    assert_eq!(news(&mut talk), ["o NotArrived", "b shown", "q NotArrived"]);
}

/// A turn with a prompt that no hook was asked for fails, and the message for what is held comes after it.
#[test]
fn what_is_held_waits_for_the_person_after_an_error() {
    let mut talk = talk();
    hook(&mut talk, "", &QUIET, &[]);
    let ended = [QUIET[0], (NEXT, End::Finished)];
    looks(&mut talk, &ended, &[], Saved::No);
    talk.hold(gift("o"));
    let ended = [ended[1], (THEN, End::Failed)];
    assert_eq!(hook(&mut talk, "", &ended, &[20]), Answer::Nothing);
    assert_eq!(
        news(&mut talk),
        ["wrote", "o NotArrived", "failed", "began"]
    );
}

#[test]
fn a_conversation_that_they_left_changes_nothing_where_they_are() {
    let mut talk = talk();
    talk.hold(gift("o"));
    given(hook(&mut talk, "", &QUIET, &[]));
    let before = talk.looks().remove(0);
    talk.show("b", true);
    news(&mut talk);
    assert_eq!(hook(&mut talk, "", &QUIET, &[]), Answer::Nothing);
    assert!(news(&mut talk).is_empty());
    // It is still looked for, there.
    assert!(talk.looks().contains(&before));
    let ended = [QUIET[0], (NEXT, End::Finished)];
    assert_eq!(looks(&mut talk, &ended, &[10], Saved::Yes), ["o Arrived"]);
    // Back there, what went on before counts no more, and so do all turns from there on.
    talk.show(HERE, true);
    hook(&mut talk, "", &ended, &[10]);
    assert_eq!(news(&mut talk), ["shown", "began"]);
}

#[test]
fn a_subagent_is_nobody_to_the_chat() {
    let payload = json!({
        "conversationId": "sub", "rootConversationId": HERE, "lastUserInput": "",
    });
    assert_eq!(read_call(&payload), None);
}

/// Whoever looks for it finds the last line, wherever that would have been cut.
#[test]
fn a_long_text_is_put_in_whole() {
    const NAME: &str = "[meridian:c1.0123456789ab]";
    for (letter, prefix) in [("X", ""), ("é", ""), ("é", "a"), ("X\n", STOPPED)] {
        for more in -40_i64..40 {
            for times in [1, 2] {
                let long = usize::try_from(i64::try_from(MOST_IN_ONE * times).unwrap() + more);
                let long = long.unwrap() - prefix.len() - NAME.len();
                let text = format!("{prefix}{}\n{NAME}", letter.repeat(long / letter.len()));
                let parts = parts(&text);
                assert!(parts.iter().all(|it| it.len() <= MOST_IN_ONE));
                assert!(parts.last().unwrap().ends_with(NAME), "{more}");
                assert_eq!(parts.concat(), text);
            }
        }
    }
    // Without such a line it is cut anywhere.
    assert_eq!(parts(&format!("a{}", "é".repeat(MOST_IN_ONE))).len(), 3);
}

/// As 1.6.5 saved them, with only the first bytes of what is in the longer fields.
#[test]
fn the_end_of_a_turn_is_read_from_its_protobuf() {
    let saved = |reason, step| {
        [
            &[8, reason, 16, 1, 24, step][..],
            &[0x4a, 3, 1, 2, 3, 0x68, 1],
        ]
        .concat()
    };
    let ends = [
        (4, End::Finished),
        (2, End::Stopped),
        (9, End::Compacted),
        (1, End::Failed),
        (77, End::Failed),
    ];
    for (reason, end) in ends {
        assert_eq!(read_end(&saved(reason, 24)), Some((end, 24)));
    }
    assert_eq!(read_end(&[8, 2]), Some((End::Stopped, 0)));
    assert_eq!(
        read_end(&[8, 4, 24, 0xac, 0x02]),
        Some((End::Finished, 300))
    );
    for broken in [&[8][..], &[0x4a, 9, 1], &[0x0b]] {
        assert_eq!(read_end(broken), None);
    }
}
