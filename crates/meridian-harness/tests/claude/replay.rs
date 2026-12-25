use super::*;

fn expect(name: &str, expected: &[&str]) -> Daemon {
    let daemon = play(&fixture(name));
    assert_eq!(shown(&daemon.outputs), expected, "{name}");
    assert_eq!(daemon.machine.ignored(), Default::default(), "{name}");
    daemon
}

#[test]
fn late_answer_continues_the_turn_and_refuses_unknown_and_repeated_answers() {
    let daemon = expect(
        "late-answer",
        &[
            "native.bound",
            "write user",
            "turn u-turn-1 Sent",
            "turn u-turn-1 Accepted",
            "turn.started u-turn-1",
            "phase Generating",
            "tool.start Write",
            "ask.opened Write",
            "phase Waiting",
            // The probe's answer for an unknown ask ID: never written.
            "answer NotSent",
            "write control_response",
            "answer Sent",
            "response.completed",
            "answer Accepted",
            "ask.closed Answered",
            "tool.end ok",
            "phase Generating",
            "stream Text I created `a.txt` in the",
            "response.completed",
            "turn.ended Ok u-turn-1",
            // The probe's second answer to the same ask: never written.
            "answer NotSent",
            "write user",
            "turn u-turn-2 Sent",
            "turn u-turn-2 Accepted",
            "turn.started u-turn-2",
            "phase Generating",
            "stream Text pear",
            "response.completed",
            "turn.ended Ok u-turn-2",
            "harness.exited Some(0)",
        ],
    );
    assert!(daemon.machine.exited());
    assert_eq!(daemon.machine.open_asks().count(), 0);
}

#[test]
fn interrupt_withdraws_the_open_ask_and_ends_the_turn_interrupted() {
    expect(
        "interrupt-control",
        &[
            "native.bound",
            "write user",
            "turn u-turn-1 Sent",
            "turn u-turn-1 Accepted",
            "turn.started u-turn-1",
            "phase Generating",
            "tool.start Write",
            "ask.opened Write",
            "phase Waiting",
            "write control_request",
            "interrupt int-1 Sent",
            "ask.closed Withdrawn",
            "phase Generating",
            "interrupt int-1 Accepted",
            "response.completed",
            "tool.end error",
            "turn.ended Interrupted u-turn-1",
            // The late allow for the withdrawn ask.
            "answer NotSent",
            "write user",
            "turn u-turn-2 Sent",
            "turn u-turn-2 Accepted",
            "turn.started u-turn-2",
            "phase Generating",
            "stream Text plum",
            "response.completed",
            "turn.ended Ok u-turn-2",
            "harness.exited Some(0)",
        ],
    );
}

#[test]
fn sigint_reads_the_same_as_an_interrupt() {
    expect(
        "sigint",
        &[
            "native.bound",
            "write user",
            "turn u-turn-1 Sent",
            "turn u-turn-1 Accepted",
            "turn.started u-turn-1",
            "phase Generating",
            "tool.start Write",
            "ask.opened Write",
            "phase Waiting",
            "ask.closed Withdrawn",
            "phase Generating",
            "response.completed",
            "tool.end error",
            "turn.ended Interrupted u-turn-1",
            "harness.exited Some(0)",
        ],
    );
}

#[test]
fn a_deny_is_an_answer_and_the_turn_ends_ok() {
    expect(
        "deny",
        &[
            "native.bound",
            "write user",
            "turn u-turn-1 Sent",
            "turn u-turn-1 Accepted",
            "turn.started u-turn-1",
            "phase Generating",
            "tool.start Write",
            "ask.opened Write",
            "phase Waiting",
            "write control_response",
            "answer Sent",
            "response.completed",
            "answer Accepted",
            "ask.closed Answered",
            "tool.end error",
            "phase Generating",
            "stream Text I couldn't create `h.txt",
            "response.completed",
            "turn.ended Ok u-turn-1",
            "harness.exited Some(0)",
        ],
    );
}

#[test]
fn a_message_sent_mid_turn_joins_the_running_turn() {
    let a = "aaaaaaaa-1111-4000-8000-00000000000a";
    let b = "bbbbbbbb-1111-4000-8000-00000000000b";
    let daemon = expect(
        "midturn",
        &[
            "native.bound",
            "write user",
            &format!("turn {a} Sent"),
            &format!("turn {a} Accepted"),
            &format!("turn.started {a}"),
            "phase Generating",
            "tool.start Bash",
            "write user",
            &format!("turn {b} Sent"),
            &format!("turn {b} Accepted"),
            "response.completed",
            "tool.end ok",
            "stream Text pear",
            "response.completed",
            &format!("turn.ended Ok {a},{b}"),
            "harness.exited Some(0)",
        ],
    );
    assert_eq!(daemon.machine.totals().turns, 1);
}

#[test]
fn run_cost_comes_from_each_result_not_the_session_total() {
    // After --resume, `total_cost_usd` (0.0016926 here) includes the earlier process.
    let totals = play(&fixture("resume")).machine.totals();
    assert_eq!(totals.turns, 2);
    assert!((totals.cost_usd - (0.00020969 + 0.00021286)).abs() < 1e-12);
    assert_eq!(totals.unpriced_turns, 0);
    assert_eq!(totals.usage.cache_read_input_tokens, 20224 + 20241);
}

#[test]
fn account_details_never_reach_an_output() {
    for name in FIXTURES {
        let daemon = play(&fixture(name));
        let text = serde_json::to_string(&daemon.outputs).unwrap();
        assert!(!text.contains("user@example.com"), "{name}");
        assert!(!text.contains("subscriptionType"), "{name}");
    }
}

/// A daemon that dies once its log holds `at` records and is replaced by a new one.
fn play_restarting(steps: &[Step], at: usize) -> (Daemon, usize, Vec<Output>) {
    let mut daemon = Daemon::default();
    let mut restart = None;
    for step in steps {
        if restart.is_none() && daemon.log.len() >= at {
            let before = daemon.outputs.len();
            daemon = daemon.restarted();
            restart = Some((before, daemon.outputs.clone()));
            daemon.outputs.clear();
        }
        daemon.step(step);
    }
    let (before, recovered) = restart.expect("restart point inside the log");
    (daemon, before, recovered)
}

fn events(outputs: &[Output]) -> Vec<&Output> {
    outputs
        .iter()
        .filter(|o| matches!(o, Output::Event(_)))
        .collect()
}

#[test]
fn a_restart_at_any_point_reaches_the_live_state() {
    for name in FIXTURES {
        let steps = fixture(name);
        let live = play(&steps);
        for at in 0..live.log.len() {
            let (restarted, before, recovered) = play_restarting(&steps, at);
            let context = format!("{name}, restart after {at} records");
            assert_eq!(restarted.machine, live.machine, "{context}");
            assert_eq!(restarted.outputs, live.outputs[before..], "{context}");
            assert_eq!(
                events(&recovered),
                events(&live.outputs[..before]),
                "{context}: replay repeats the live events"
            );
            assert!(
                !recovered.iter().any(|o| matches!(
                    o,
                    Output::Intent { state: IntentState::NotSent | IntentState::Unknown, .. }
                        if !live.outputs[..before].contains(o)
                )),
                "{context}: every journaled line was in the log"
            );
        }
    }
}

fn position(log: &[LogRecord], from: usize, needle: &str) -> usize {
    from + log[from..]
        .iter()
        .position(|r| matches!(r, LogRecord::Stdout(l) | LogRecord::Input(l) if l.contains(needle)))
        .unwrap_or_else(|| panic!("{needle} not in log"))
}

#[test]
fn a_turn_whose_line_never_reached_the_log_is_not_sent() {
    let steps = fixture("late-answer");
    let mut daemon = Daemon::default();
    let first_input = steps
        .iter()
        .position(|s| matches!(s, Step::In(l) if l.contains("\"user\"")))
        .unwrap();
    for step in &steps[..first_input] {
        daemon.step(step);
    }
    let turn = IntentRef::Turn(IntentId("u-turn-1".into()));
    // The line is handed to the holder, and the daemon dies before the holder logs it.
    let (machine, outputs) = std::mem::take(&mut daemon.machine).step(Input::Intent(
        intent_for(match &steps[first_input] {
            Step::In(l) => l,
            _ => unreachable!(),
        })
        .unwrap(),
    ));
    daemon.machine = machine;
    daemon.journaled.push(turn.clone());
    assert_eq!(shown(&outputs), ["write user"]);

    let mut next = daemon.restarted();
    assert_eq!(next.machine.intent_state(&turn), Some(IntentState::NotSent));
    assert!(shown(&next.outputs).ends_with(&["turn u-turn-1 NotSent".to_string()]));
    assert!(!next.machine.turn_active());
    // Never written again; a new message goes as a new intent.
    let again = next.feed(Input::Intent(Intent::SendTurn {
        id: IntentId("u-turn-1".into()),
        text: "x".into(),
    }));
    assert_eq!(shown(&again), ["turn u-turn-1 NotSent"]);
    let fresh = next.intend(Intent::SendTurn {
        id: IntentId("u-turn-9".into()),
        text: "x".into(),
    });
    assert!(fresh.is_some());
}

#[test]
fn a_turn_logged_before_its_acknowledgement_is_sent_then_accepted() {
    let steps = fixture("late-answer");
    let live = play(&steps);
    let at = position(&live.log, 0, "\"uuid\":\"u-turn-1\"") + 1;
    let (restarted, before, recovered) = play_restarting(&steps, at);
    let turn = IntentRef::Turn(IntentId("u-turn-1".into()));
    assert_eq!(shown(&recovered).last().unwrap(), "turn u-turn-1 Sent");
    assert_eq!(shown(&restarted.outputs)[0], "turn u-turn-1 Accepted");
    assert_eq!(
        restarted.machine.intent_state(&turn),
        Some(IntentState::Accepted)
    );
    assert_eq!(restarted.outputs, live.outputs[before..]);
}

#[test]
fn a_restart_mid_turn_resumes_the_turn() {
    let steps = fixture("midturn");
    let live = play(&steps);
    let at = position(&live.log, 0, "\"tool_use\"") + 1;
    let mut daemon = Daemon::default();
    for step in &steps {
        if daemon.log.len() == at {
            break;
        }
        daemon.step(step);
    }
    let next = daemon.restarted();
    assert!(next.machine.turn_active());
    let (restarted, _, _) = play_restarting(&steps, at);
    assert_eq!(restarted.machine, live.machine);
}

#[test]
fn an_ask_open_across_a_restart_is_found_in_the_log_and_answered() {
    let steps = fixture("holder-daemon-restart");
    // Daemon 1 is killed when it sees the ask; Claude writes one more line meanwhile.
    let ask_line = steps
        .iter()
        .position(|s| matches!(s, Step::Out(l) if l.contains("can_use_tool")))
        .unwrap();
    let mut first = Daemon::default();
    for step in &steps[..=ask_line + 1] {
        first.step(step);
    }
    let mut second = first.restarted();
    let asks: Vec<_> = second.machine.open_asks().cloned().collect();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].id.0, "cc72ee9f-3a02-4d8d-ac65-32cc222b1339");
    assert_eq!(asks[0].tool_name, "Write");

    let recorded = steps
        .iter()
        .rev()
        .find_map(|s| match s {
            Step::In(l) if l.contains("control_response") => Some(l.clone()),
            _ => None,
        })
        .unwrap();
    let written = second
        .intend(Intent::Answer {
            ask: asks[0].id.clone(),
            decision: Decision::Allow {
                updated_input: None,
            },
        })
        .expect("an open ask is answered");
    let parse = |l: &str| serde_json::from_str::<Value>(l).unwrap();
    assert_eq!(
        parse(&written),
        parse(&recorded),
        "the line daemon 2 wrote in the probe"
    );

    for step in &steps[ask_line + 2..] {
        if !matches!(step, Step::In(l) if l.contains("control_response")) {
            second.step(step);
        }
    }
    assert_eq!(second.machine, play(&steps).machine);
    let tail = shown(&second.outputs);
    assert!(
        tail.contains(&"turn.ended Ok u-turn-1".to_string()),
        "{tail:?}"
    );
    assert_eq!(tail.last().unwrap(), "harness.exited Some(143)");
}

#[test]
fn a_harness_that_dies_mid_turn_leaves_its_unacknowledged_intents_unknown() {
    let steps = fixture("late-answer");
    let mut daemon = Daemon::default();
    // Up to the open ask, then a turn queued behind it whose acknowledgement never comes.
    for step in steps
        .iter()
        .take_while(|s| !matches!(s, Step::In(l) if l.contains("control_response")))
    {
        daemon.step(step);
    }
    daemon.intend(Intent::SendTurn {
        id: IntentId("late".into()),
        text: "x".into(),
    });
    let ask = daemon.machine.open_asks().next().unwrap().id.clone();
    let start = daemon.outputs.len();
    daemon.record(LogRecord::Exit(Exit {
        code: None,
        signal: Some(9),
        incomplete_cleanup: false,
    }));
    assert_eq!(
        shown(&daemon.outputs[start..]),
        [
            "turn.ended Error u-turn-1",
            "ask.closed HarnessExited",
            "turn late Unknown",
            "harness.exited None",
        ]
    );
    let refused = daemon.feed(Input::Intent(Intent::Answer {
        ask,
        decision: Decision::Deny {
            message: "x".into(),
        },
    }));
    assert_eq!(shown(&refused), ["answer NotSent"]);
    let refused = daemon.feed(Input::Intent(Intent::SendTurn {
        id: IntentId("after".into()),
        text: "x".into(),
    }));
    assert_eq!(shown(&refused), ["turn after NotSent"]);
}

#[test]
fn ending_closes_stdin_and_later_turns_are_not_sent() {
    let mut daemon = Daemon::default();
    let end = daemon.feed(Input::Intent(Intent::End));
    assert_eq!(shown(&end), ["holder CloseStdin"]);
    daemon.record(LogRecord::Control(Control::CloseStdin));
    let refused = daemon.feed(Input::Intent(Intent::SendTurn {
        id: IntentId("t".into()),
        text: "x".into(),
    }));
    assert_eq!(shown(&refused), ["turn t NotSent"]);
}

#[test]
fn unreadable_lines_are_counted_and_change_nothing() {
    let mut daemon = play(&fixture("late-answer")[..3]);
    let before = daemon.machine.clone();
    for line in [
        "{\"type\":\"assistant\",\"message\":",
        "not json",
        "{\"type\":\"brand_new_kind\",\"x\":1}",
        "{\"no_type\":true}",
        "{\"type\":\"result\",\"usage\":\"not an object\"}",
        "[]",
    ] {
        let outputs = daemon.feed(Input::Log(LogRecord::Stdout(line.into())));
        assert!(outputs.is_empty(), "{line}");
    }
    daemon.feed(Input::Log(LogRecord::Stderr("warning: something".into())));
    daemon.feed(Input::Log(LogRecord::Input("{bad".into())));
    let ignored = daemon.machine.ignored();
    assert_eq!((ignored.malformed, ignored.unknown), (3, 4));
    // Only the counters moved.
    assert_eq!(daemon.machine.native_id(), before.native_id());
    assert_eq!(daemon.machine.totals(), before.totals());
    assert!(!daemon.machine.turn_active());
}

#[test]
fn flow_partial_stream_replays_four_turns_without_duplicate_text() {
    use meridian_harness::{StreamKind, TurnOutcome};

    let daemon = play(&fixture("flow-partial-stream"));
    assert_eq!(daemon.machine.ignored(), Default::default());
    assert!(daemon.machine.exited());
    assert_eq!(daemon.machine.totals().turns, 4);

    // Split events into per-turn slices (from TurnStarted through TurnEnded).
    let events: Vec<&HarnessEvent> = daemon
        .outputs
        .iter()
        .filter_map(|o| match o {
            Output::Event(e) => Some(e),
            _ => None,
        })
        .collect();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::AskOpened { .. })),
        "dontAsk + allowedTools should produce zero asks"
    );

    let mut turns: Vec<Vec<&HarnessEvent>> = Vec::new();
    let mut current: Option<Vec<&HarnessEvent>> = None;
    for event in &events {
        if matches!(event, HarnessEvent::TurnStarted { .. }) {
            current = Some(vec![*event]);
        } else if let Some(buf) = &mut current {
            buf.push(*event);
            if matches!(event, HarnessEvent::TurnEnded { .. }) {
                turns.push(current.take().unwrap());
            }
        }
    }
    assert_eq!(turns.len(), 4);

    fn text_deltas<'a>(turn: &[&'a HarnessEvent]) -> Vec<&'a str> {
        turn.iter()
            .filter_map(|e| match e {
                HarnessEvent::Stream {
                    kind: StreamKind::Text,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    // Turn 1: partial text deltas without duplication on the subsequent assistant line.
    assert_eq!(text_deltas(&turns[0]), ["PONG1 ", "7429"]);
    assert!(matches!(
        turns[0].last(),
        Some(HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Ok,
            final_text: Some(text),
            ..
        }) if text == "PONG1 7429"
    ));

    // Turn 2: MCP tool call executes without asks, then streams text deltas without duplication.
    assert!(turns[1].iter().any(|e| matches!(
        e,
        HarnessEvent::ToolStart { name, .. } if name == "mcp__flow__ping"
    )));
    assert!(turns[1].iter().any(|e| matches!(
        e,
        HarnessEvent::ToolEnd {
            is_error: false,
            ..
        }
    )));
    let turn2_streamed: String = text_deltas(&turns[1]).concat();
    assert!(turn2_streamed.starts_with("The ping tool returned `{\"pong\":true}`."));
    assert!(matches!(
        turns[1].last(),
        Some(HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Ok,
            final_text: Some(text),
            ..
        }) if text == &turn2_streamed
    ));

    // Turn 3: partial text delta before interrupt, no duplicate on aborted assistant, ends Interrupted.
    assert_eq!(text_deltas(&turns[2]), ["1. The sun"]);
    assert!(matches!(
        turns[2].last(),
        Some(HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted,
            ..
        })
    ));
    assert_eq!(
        daemon
            .machine
            .intent_state(&IntentRef::Interrupt(IntentId("req-int-1".into()))),
        Some(IntentState::Accepted)
    );

    // Turn 4: warm follow-up after Turn 3's late `cancelled` lifecycle event.
    assert_eq!(text_deltas(&turns[3]), ["AFTER_INTER", "RUPT"]);
    assert!(matches!(
        turns[3].last(),
        Some(HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Ok,
            final_text: Some(text),
            ..
        }) if text == "AFTER_INTERRUPT"
    ));
}

#[test]
fn thinking_deltas_stream_reasoning_without_duplicating_assistant_and_skip_subagents() {
    use meridian_harness::StreamKind;

    let mut daemon = Daemon::default();
    daemon.intend(Intent::SendTurn {
        id: IntentId("t1".into()),
        text: "think".into(),
    });
    for line in [
        r#"{"type":"command_lifecycle","command_uuid":"t1","state":"queued"}"#,
        r#"{"type":"command_lifecycle","command_uuid":"t1","state":"started"}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":1,"output_tokens":1}}}}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"step 1 "}}}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"step 2"}}}"#,
        // Subagent stream event must be skipped completely.
        r#"{"type":"stream_event","parent_tool_use_id":"toolu_sub","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"subagent noise"}}}"#,
        // Full assistant line for msg_1 must NOT duplicate the streamed thinking block.
        r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"msg_1","content":[{"type":"thinking","thinking":"step 1 step 2"}],"usage":{"input_tokens":1,"output_tokens":5}}}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_stop","index":0}}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_delta","usage":{"input_tokens":1,"output_tokens":10}}}"#,
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_stop"}}"#,
    ] {
        daemon.record(LogRecord::Stdout(line.into()));
    }
    assert_eq!(daemon.machine.ignored(), Default::default());
    let streams: Vec<(StreamKind, &str)> = daemon
        .outputs
        .iter()
        .filter_map(|o| match o {
            Output::Event(HarnessEvent::Stream { kind, text }) => Some((*kind, text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        streams,
        [
            (StreamKind::Reasoning, "step 1 "),
            (StreamKind::Reasoning, "step 2"),
        ]
    );
}
