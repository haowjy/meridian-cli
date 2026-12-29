use super::*;

const HERE: &str = "here";
const LAST: Mark = Mark { turn: 3, step: 9 };

/// The last turn ended by itself, and nobody has written since.
const QUIET: Before = Before {
    mark: LAST,
    was_stopped: false,
    has_prompt: false,
};
const PROMPTED: Before = Before {
    has_prompt: true,
    ..QUIET
};
const STOPPED_BEFORE: Before = Before {
    was_stopped: true,
    ..QUIET
};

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
    talk.show(HERE);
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

fn seen(end: Option<End>, saved: Saved) -> Seen {
    Seen {
        end,
        has_prompt: false,
        saved,
    }
}

/// What the look at each is, in the order of [`Talk::watches`].
fn look(talk: &mut Talk, end: Option<End>, saved: Saved) -> Vec<String> {
    for watch in talk.watches() {
        talk.saw(&watch, Some(seen(end, saved)), false);
    }
    news(talk)
}

#[test]
fn what_is_held_goes_into_the_turn_that_the_message_begins() {
    let mut talk = talk();
    talk.hold(gift("o"));
    assert!(talk.holds("o") && news(&mut talk).is_empty());
    let text = given(talk.called(&call("earlier"), Some(QUIET)));
    assert_eq!(text, "a report\n[meridian:o]");
    assert!(!talk.holds("o"));
    assert_eq!(news(&mut talk), ["began"]);
    // It didn't come too late.
    talk.give_up("o");
    assert!(look(&mut talk, None, Saved::No).is_empty());
    assert!(look(&mut talk, None, Saved::Yes).is_empty());
    assert_eq!(look(&mut talk, None, Saved::Answered), ["o Arrived"]);
    assert_eq!(
        look(&mut talk, Some(End::Finished), Saved::Answered),
        ["ended"]
    );
    assert!(talk.watches().is_empty(), "nothing is left to look for");
}

#[test]
fn after_an_esc_it_says_that_the_work_stays_stopped() {
    let says_so = |talk: &mut Talk, before| {
        talk.hold(gift("o"));
        given(talk.called(&call(""), Some(before))).contains("pressed Esc")
    };
    assert!(says_so(&mut talk(), STOPPED_BEFORE));
    assert!(!says_so(&mut talk(), QUIET));
    // The person has gone on since, or the turn runs already.
    let prompted = Before {
        has_prompt: true,
        ..STOPPED_BEFORE
    };
    assert!(!says_so(&mut talk(), prompted));
    let mut talk = talk();
    talk.called(&call(""), Some(STOPPED_BEFORE));
    assert!(!says_so(&mut talk, STOPPED_BEFORE));
}

#[test]
fn a_persons_prompt_asks_for_what_goes_along() {
    let mut talk = talk();
    assert_eq!(talk.called(&call("hello"), Some(PROMPTED)), Answer::Ask);
    assert_eq!(news(&mut talk), ["began", "wrote"]);
    assert!(given(talk.along(gift("o"))).contains("a report"));
    // Nothing more with the calls after it.
    assert_eq!(talk.called(&call("hello"), Some(PROMPTED)), Answer::Nothing);
    assert_eq!(
        look(&mut talk, Some(End::Stopped), Saved::Yes),
        ["wrote", "ended", "o Arrived"]
    );

    // The person was first, so theirs is the turn that takes what was held.
    talk.hold(gift("p"));
    given(talk.called(&call("again"), Some(PROMPTED)));
    assert_eq!(news(&mut talk), ["began", "wrote"]);

    // They stopped it before the answer came.
    look(&mut talk, Some(End::Stopped), Saved::Yes);
    assert_eq!(talk.along(gift("q")), Answer::Nothing);
    assert_eq!(news(&mut talk), ["q NotArrived"]);
}

/// `agy` hadn't saved it yet when it asked the hook.
#[test]
fn a_prompt_that_the_hook_missed_counts_too() {
    let mut talk = talk();
    assert_eq!(talk.called(&call(""), Some(QUIET)), Answer::Nothing);
    let turn = talk.watches().remove(0);
    let end = Seen {
        has_prompt: true,
        ..seen(Some(End::Finished), Saved::No)
    };
    talk.saw(&turn, Some(end), false);
    assert_eq!(news(&mut talk), ["began", "wrote", "ended"]);
}

#[test]
fn nothing_is_put_before_a_summary() {
    let mut talk = talk();
    talk.hold(gift("o"));
    let compact = call("/compact keep the names");
    assert_eq!(talk.called(&compact, Some(PROMPTED)), Answer::Nothing);
    assert!(talk.holds("o"));
    // The message that came meanwhile begins a turn after it, and what they typed last is still that.
    given(talk.called(&compact, Some(QUIET)));
}

#[test]
fn what_became_of_it_is_what_was_saved() {
    let rules = [
        (Some((None, Saved::Compacted)), false, vec!["o Unknown"]),
        (
            Some((Some(End::Finished), Saved::Yes)),
            false,
            vec!["ended", "o Arrived"],
        ),
        // The hook was too slow, or somebody else took it. It would be the same again.
        (
            Some((Some(End::Finished), Saved::No)),
            false,
            vec!["ended", "o NotArrived", "waits"],
        ),
        (
            Some((Some(End::Failed), Saved::Yes)),
            false,
            vec!["failed", "o Arrived"],
        ),
        (None, false, vec!["unreadable"]),
        // `agy` is gone.
        (Some((None, Saved::Yes)), true, vec!["o Arrived"]),
        (Some((None, Saved::No)), true, vec!["o NotArrived", "waits"]),
        (None, true, vec!["unreadable", "o Unknown"]),
    ];
    for (seen, is_over, expected) in rules {
        let mut talk = talk();
        talk.hold(gift("o"));
        given(talk.called(&call(""), Some(QUIET)));
        news(&mut talk);
        let seen = seen.map(|(end, saved)| self::seen(end, saved));
        for watch in talk.watches() {
            talk.saw(&watch, seen, is_over);
        }
        assert_eq!(news(&mut talk), expected, "{seen:?} {is_over}");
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
    assert_eq!(left(|it| it.show("b")), ["o NotArrived", "b shown"]);
    assert_eq!(left(Talk::end), ["o NotArrived"]);
    assert_eq!(
        left(|it| {
            it.called(&call(""), None);
        }),
        ["unreadable", "o NotArrived", "waits"]
    );
    // One at a time, and only for the one on the screen.
    let mut talk = talk();
    talk.hold(gift("o"));
    talk.hold(gift("p"));
    talk.give_up("p");
    assert_eq!(news(&mut talk), ["p NotArrived"]);
    talk.show("b");
    talk.hold(gift("q"));
    assert_eq!(news(&mut talk), ["o NotArrived", "b shown", "q NotArrived"]);
}

#[test]
fn a_conversation_that_they_left_changes_nothing_where_they_are() {
    let mut talk = talk();
    talk.hold(gift("o"));
    given(talk.called(&call(""), Some(QUIET)));
    let turn = talk.watches().remove(0);
    talk.show("b");
    news(&mut talk);
    assert_eq!(talk.called(&call(""), Some(QUIET)), Answer::Nothing);
    let end = seen(Some(End::Finished), Saved::Yes);
    talk.saw(&turn, Some(end), false);
    assert!(news(&mut talk).is_empty());
    // It is still looked for, there.
    assert_eq!(
        look(&mut talk, Some(End::Finished), Saved::Yes),
        ["o Arrived"]
    );
}

#[test]
fn a_subagent_is_nobody_to_the_chat() {
    let payload = json!({
        "conversationId": "sub", "rootConversationId": HERE, "lastUserInput": "",
    });
    assert_eq!(read_call(&payload), None);
}

#[test]
fn a_long_text_is_put_in_whole() {
    let text = format!("a{}", "é".repeat(MOST_IN_ONE));
    let parts = parts(&text);
    assert_eq!(parts.len(), 3);
    assert!(parts.iter().all(|it| it.len() <= MOST_IN_ONE));
    assert_eq!(parts.concat(), text);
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
