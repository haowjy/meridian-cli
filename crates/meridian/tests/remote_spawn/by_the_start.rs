//! The random key of a start is the one name of a spawn between the two machines. What is counted, a handle or the ID of an
//! assignment, comes again after a restore, and a thread goes on to other things.
//!
//! **Each goes over every operation that another machine may ask for of a thread**, by the registry, so that a later one
//! can't go around it.

use super::home::{Home, LIMIT, output_of};
use super::one_side::{
    Hand, K, accepted, answer_of, cancelled, ended, error, handle_of, hub, real, report, started,
};
use super::serving::Hub;
use super::{AGENT, LONG, two, until};
use meridian::limits::{Claim, Who};
use meridian::registry::OPERATIONS;
use meridian::wire::{ClientRequest, ClientResponse, NEVER_STARTED, RemoteScope, Status};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One of each. An operation that needs a field which isn't here has to be given it.
fn all_about(target: &str) -> Vec<ClientRequest> {
    let remote = OPERATIONS.iter().filter(|it| {
        // The other two name the start in a way of their own.
        use RemoteScope::{Agreed, None, Spawn};
        !matches!(it.remote_scope, None | Agreed | Spawn)
    });
    let requests = remote.map(|it| {
        let request = json!({
            "op": it.name, "handle": target, "assignment": "x", "timeout_ms": 1000, "text": "for the first",
            "may_join": true, "env": [], "request_id": "ask-1", "allow": true, "limit": 1, "reason": "x",
        });
        serde_json::from_value::<ClientRequest>(request).expect(it.name)
    });
    let mut requests: Vec<_> = requests
        .filter_map(|mut it| it.target_mut().is_some().then_some(it))
        .collect();
    assert!(requests.len() >= 8, "{requests:?}");
    // After it there is nothing left to ask.
    requests.sort_by_key(|it| it.op() == "spawn.cancel");
    requests
}

/// The owner's own, which asks for a permission.
fn asks(desk: &Home, args: &[&str]) {
    let args = [
        &["spawn", "--bg", "--prompt", "for its owner"],
        args,
        &["--arg", "--permission"],
    ];
    desk.run(&args.concat());
}

/// None of these reaches what the thread is on now, or tells of it.
fn nothing_passes(desk: &Home, laptop: &Hand, there: &str, check: impl Fn(&str, ClientResponse)) {
    let _person = desk.attend(there);
    desk.wait_until(there, |it| !it.permissions.is_empty());
    let before = desk.said(there);
    for request in all_about(K) {
        let op = request.op();
        let answer = laptop.ask(None, request);
        let told = json!(answer).to_string();
        for words in ["its owner", "/etc/hosts", "\"proc_num\":2"] {
            assert!(!told.contains(words), "{op}: {told}");
        }
        check(op, answer);
        assert_eq!(desk.said(there), before, "{op}");
    }
    let stands = desk.show(there);
    assert!(
        !stands.ended && !stands.permissions.is_empty(),
        "{stands:?}"
    );
}

#[test]
fn what_is_asked_of_a_spawn_never_reaches_what_its_thread_does_afterwards() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let there = handle_of(laptop.ask(Some(K), started(&LONG)));
    desk.wait_until(&there, |it| it.native_id.is_some());
    // One that is attached all the while.
    let attach = json!({"op": "thread.attach", "handle": K});
    let attached = laptop.send(None, Who::Owner, serde_json::from_value(attach).unwrap());
    let first = attached.recv_timeout(LIMIT).unwrap();
    assert!(
        matches!(first, Some(ClientResponse::Thread(_))),
        "{first:?}"
    );

    laptop.ask(None, cancelled(K));
    // The report isn't taken yet.
    let _owed = laptop.next();
    asks(&desk, &["--continue", &there]);
    nothing_passes(&desk, &laptop, &there, |op, answer| match (op, answer) {
        ("spawn.show", ClientResponse::Thread(it))
        | ("spawn.wait", ClientResponse::Waited { thread: it, .. }) => {
            assert_eq!((it.status, it.ended), (Status::Cancelled, true));
        }
        (_, ClientResponse::Error { code, .. }) if code == "superseded" => {}
        other => panic!("{other:?}"),
    });
    let all: Vec<_> = attached.iter().flatten().collect();
    let told = json!(all).to_string();
    assert!(
        !told.contains("its owner") && !told.contains("/etc/hosts"),
        "{told}"
    );
    let last = json!(all.last().unwrap());
    assert_eq!(last["error"]["code"], "superseded", "{last}");
}

#[test]
fn a_machine_that_was_set_back_takes_no_other_spawn_for_the_one_that_is_meant() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let before = desk.backed_up();
    let there = handle_of(laptop.ask(Some(K), started(&LONG)));
    desk.wait_until(&there, |it| it.native_id.is_some());
    desk.set_back(&before);
    asks(&desk, &["--harness", "fake", "--program", AGENT]);
    // It has the same name, and so has its assignment.
    nothing_passes(&desk, &laptop, &there, |op, answer| match answer {
        ClientResponse::Error { code, .. } => assert_eq!(code, NEVER_STARTED, "{op}"),
        other => panic!("{op}: {other:?}"),
    });
}

/// The other side of it: whatever is asked here of such a spawn goes out with its key.
#[test]
fn whatever_is_asked_of_a_spawn_elsewhere_names_its_start() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    desk.hears_looks();
    for request in all_about("p2") {
        let op = request.op();
        std::thread::scope(|scope| {
            let sent = scope.spawn(|| laptop.ask(Claim::Owner, None, request));
            let mut heard = desk.next();
            let named = match &heard.request {
                ClientRequest::RemoteCancel { start } => start.clone(),
                _ => heard.request.target_mut().unwrap().clone(),
            };
            assert_eq!(named, key, "{op}");
            heard.answer(error(NEVER_STARTED));
            sent.join().unwrap();
        });
    }
}

/// `desk/p2` is that spawn when somebody attaches to it, and desk's own thread once it is over.
#[test]
fn whoever_is_attached_to_a_spawn_there_stays_with_it() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let [here, there] = laptop.start_long(&desk);
    let mut attach = laptop.command(&["attach", &format!("desk/{there}")]);
    let attach = attach.stdin(Stdio::piped()).stdout(Stdio::null());
    let mut attach = attach.stderr(Stdio::piped()).spawn().unwrap();
    let mut typed = attach.stdin.take().unwrap();
    let told = Arc::new(Mutex::new(String::new()));
    let (lines, all) = (attach.stderr.take().unwrap(), told.clone());
    let reads = std::thread::spawn(move || {
        for line in BufReader::new(lines).lines().map_while(Result::ok) {
            *all.lock().unwrap() += &line;
        }
    });
    let tells = |words: &str| until(words, || told.lock().unwrap().contains(words));
    tells(&format!("[{here} running]"));
    desk.run(&["spawn", "cancel", &there]);
    laptop.end(&here);
    laptop.kill_daemon();
    let its_owners = ["--prompt", "for its owner", "--arg", "--hold-ms"];
    let args = [&["spawn", "--bg", "--continue", &there][..], &its_owners];
    desk.run(&[&args.concat()[..], &["--arg", "600000"]].concat());
    tells(&format!("[{here} cancelled"));
    writeln!(typed, "for the first alone").unwrap();
    // Refused, as the spawn that it is for is over.
    tells(&format!("{here} "));
    drop(typed);
    output_of(attach);
    reads.join().unwrap();
    let journal = desk.said(&there);
    assert!(
        journal.contains("for its owner") && !journal.contains("for the first alone"),
        "{journal}"
    );
}

/// What a command shows after it has ended the spawn is that one.
#[test]
fn a_command_that_asks_twice_asks_twice_about_the_same() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    let done = laptop.in_background(&["spawn", "done", "desk/p7", "--json"]);
    let mut heard = desk.next();
    assert!(matches!(heard.request, ClientRequest::Done { .. }));
    assert_eq!(*heard.request.target_mut().unwrap(), key);
    let taken = desk.ask(None, report("p2", &key, &ended(&laptop, "all of it")));
    assert!(matches!(taken, ClientResponse::Done), "{taken:?}");
    heard.done();
    desk.hears_nothing();
    let shown = answer_of(done);
    assert_eq!(shown["handle"], "p2", "{shown}");
    assert_eq!(shown["report"], "all of it", "{shown}");
}

/// Desk says on one connection that it is over, and brings the report on another. That one may be the slower.
#[test]
fn whoever_is_attached_hears_of_the_end_also_when_the_report_comes_last() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    // Its stdin has ended, so it stays only until the spawn is over.
    let mut attached = laptop.in_background(&["attach", "p2"]);
    let heard = desk.next();
    assert!(matches!(heard.request, ClientRequest::Attach { .. }));
    let state = ended(&laptop, "all of it");
    heard.says(ClientResponse::Thread(Box::new(state.clone())));
    std::thread::sleep(Duration::from_secs(1));
    let taken = desk.ask(None, report("p2", &key, &state));
    assert!(matches!(taken, ClientResponse::Done), "{taken:?}");
    // Later the hub gives up desk, which says nothing more, and it would ask again.
    let begun = Instant::now();
    until("its end", || attached.try_wait().unwrap().is_some());
    assert!(begun.elapsed() < Duration::from_secs(30));
    let output = output_of(attached);
    assert!(output.status.success(), "{output:?}");
}
