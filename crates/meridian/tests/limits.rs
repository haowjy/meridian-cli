//! What an agent is held to, compared with what another one is, and as earlier builds wrote it.

use meridian::daemon::state::{Entry, State};
use meridian::grants::{Grant, Grants};
use meridian::limits::{Limits, Sandbox};
use meridian::wire::PortableGrant;
use meridian_engine::adapter::NetworkPolicy::{self, Filtered, Off, Open};
use meridian_engine::adapter::RootMode::{self, Ro, Rw};
use proptest::prelude::*;

fn grants(all: &[(&str, RootMode)]) -> Grants {
    let all = all.iter().map(|(path, mode)| Grant {
        path: path.into(),
        mode: *mode,
    });
    Grants::new(all).unwrap()
}

fn limits(sandbox: Sandbox, given: &[(&str, RootMode)]) -> Limits {
    Limits::new(true, 2, sandbox, grants(given), sandbox.network())
}

#[test]
fn only_a_limited_agent_is_held_to_its_grants() {
    use Sandbox::{DangerFullAccess, Default, ReadOnly, WorkspaceWrite};
    let (root, part, other) = (
        [("/w/root", Rw)],
        [("/w/root", Ro), ("/w/root/a", Rw)],
        [("/w/other", Rw)],
    );
    let free = limits(Default, &root);
    let held = limits(WorkspaceWrite, &part);
    for elsewhere in [&root[..], &part, &other] {
        // It could do all of that with its shell.
        assert!(free.cover(&limits(DangerFullAccess, elsewhere)));
        // What it is held to, itself or by whoever wakes it, is what the limited one was given.
        let wider = limits(DangerFullAccess, elsewhere);
        for both in [held.and(&wider), wider.and(&held)] {
            assert_eq!(both, held);
        }
        assert!(!held.cover(&wider));
    }
    assert!(!limits(DangerFullAccess, &root).cover(&free));
    assert!(held.cover(&limits(ReadOnly, &part)));
    assert!(held.cover(&limits(ReadOnly, &root)));
    assert!(!held.cover(&limits(ReadOnly, &other)));
    let nowhere = held.and(&limits(WorkspaceWrite, &other));
    assert_eq!(*nowhere.grants(), Grants::default());
    let mut online = held.clone();
    online.network = Open;
    assert!(online.cover(&held) && !held.cover(&online));
    assert_eq!(online.and(&held), held);
}

/// So that what one is held to compares with what it can do.
#[test]
fn in_a_sandbox_that_only_reads_no_grant_is_to_write() {
    use Sandbox::{DangerFullAccess, ReadOnly, WorkspaceWrite};
    let (written, read) = ([("/w/root", Rw)], [("/w/root", Ro)]);
    let reader = limits(ReadOnly, &read);
    let writer = limits(WorkspaceWrite, &written);
    let free = limits(DangerFullAccess, &written);
    let recorded =
        r#"{"may_spawn":true,"remaining_depth":2,"workspace":"/w/root","sandbox":"read-only"}"#;
    for made in [
        limits(ReadOnly, &written),
        writer.clone().capped(ReadOnly),
        free.clone().capped(ReadOnly),
        limits(ReadOnly, &written).and(&writer),
        free.and(&limits(ReadOnly, &written)),
        serde_json::from_str(recorded).unwrap(),
    ] {
        assert_eq!(made, reader);
        assert!(limits(WorkspaceWrite, &read).cover(&made));
    }
    assert!(!limits(WorkspaceWrite, &read).cover(&writer));
}

/// Their homes are read as they are.
#[test]
fn a_journal_of_an_earlier_build_gives_one_grant_on_its_workspace() {
    let journals = include_str!("fixtures/earlier-journals.jsonl");
    let mut seen = 0;
    for journal in journals.lines() {
        let entry: Entry = serde_json::from_str(journal).unwrap();
        // This build writes the new form alone, and reads that back.
        let again = serde_json::to_string(&entry).unwrap();
        assert!(!again.contains("\"workspace\""), "{again}");
        for entry in [entry, serde_json::from_str(&again).unwrap()] {
            let mut state = State::default();
            state.apply(entry);
            let expected = |depth| {
                let mut limits = limits(Sandbox::Default, &[("/w/root", Rw)]);
                limits.remaining_depth = depth;
                limits
            };
            let process = &state.process;
            let depth = if process.remote().is_some() { 1 } else { 2 };
            assert_eq!(state.granted, Some(expected(depth)));
            assert_eq!(process.limits(), Some(expected(depth)));
            if let Some(remote) = process.remote() {
                let portable = remote.asked.start.limits.as_ref().unwrap();
                let whole = PortableGrant {
                    place: String::new(),
                    mode: Rw,
                };
                assert_eq!((&portable.grants, &portable.network), (&vec![whole], &Open));
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 2);
}

/// It gave an agent's process its limits alone. They are all that is known of the profile, until that is read again.
#[test]
fn an_agent_of_an_earlier_build_is_held_to_what_its_last_process_was() {
    use Sandbox::{Default, ReadOnly};
    let journals = include_str!("fixtures/earlier-journals.jsonl");
    let journal = journals.lines().find(|it| it.contains("process.started"));
    let state_of = |agent: Option<&str>| {
        let mut entry: serde_json::Value = serde_json::from_str(journal.unwrap()).unwrap();
        let facts = entry["facts"].as_array_mut().unwrap();
        let start = facts.iter_mut().find(|it| it["type"] == "process.started");
        let recipe = &mut start.unwrap()["recipe"];
        recipe["agent"] = agent.into();
        recipe["limits"]["sandbox"] = "read-only".into();
        let mut state = State::default();
        state.apply(serde_json::from_value(entry).unwrap());
        state
    };
    let next = |state: &State| state.next_limits().unwrap().sandbox();
    let mut state = state_of(Some("reader"));
    assert_eq!(next(&state), ReadOnly);
    let rebuild = r#"{"ts_ms":1,"facts":[{"type":"recipe.rebuild_on_next_start"}]}"#;
    state.apply(serde_json::from_str(rebuild).unwrap());
    assert_eq!(next(&state), Default);
    // Without a profile it was held only by whoever woke it.
    assert_eq!(next(&state_of(None)), Default);
}

/// A session of Python Meridian says nothing about it either.
#[test]
fn a_sandbox_of_which_nothing_else_is_known_has_no_network() {
    let read = |sandbox: &str| -> Limits {
        let written = format!(
            r#"{{"may_spawn":true,"remaining_depth":1,"workspace":"/w//root/","sandbox":"{sandbox}"}}"#
        );
        serde_json::from_str(&written).unwrap()
    };
    assert_eq!(read("workspace-write").network, Off);
    assert_eq!(read("danger-full-access").network, Open);
    let written = serde_json::to_string(&read("default").grants()).unwrap();
    let written = written.replace(r"\\", "/");
    assert_eq!(written, r#"[{"path":"/w/root","mode":"rw"}]"#);
    for path in ["", "w", "/w/../x"] {
        let written = format!(
            r#"{{"may_spawn":true,"remaining_depth":1,"workspace":"{path}","sandbox":"default"}}"#
        );
        assert!(serde_json::from_str::<Limits>(&written).is_err(), "{path}");
    }
}

const HOSTS: [&str; 7] = [
    "*.org",
    "a.org",
    "*.a.org",
    "b.a.org",
    "*.b.a.org",
    "ba.org",
    "A.org",
];

/// Every host that one of them names, and one below each.
fn hosts() -> impl Iterator<Item = String> {
    let names = HOSTS
        .iter()
        .map(|it| it.trim_start_matches("*.").to_lowercase());
    names.flat_map(|it| [format!("x.y.{it}"), it])
}

fn modelled(policy: &NetworkPolicy, host: &str) -> bool {
    let is_in = |all: &[String]| {
        all.iter().any(|it| {
            let it = it.to_lowercase();
            match it.strip_prefix("*.") {
                Some(it) => host
                    .strip_suffix(it)
                    .is_some_and(|below| below.ends_with('.')),
                None => host == it,
            }
        })
    };
    match policy {
        Off => false,
        Open => true,
        Filtered {
            allow_hosts,
            deny_hosts,
        } => is_in(allow_hosts) && !is_in(deny_hosts),
    }
}

fn policy() -> impl Strategy<Value = NetworkPolicy> {
    let some = || prop::collection::vec(prop::sample::select(&HOSTS[..]), 0..4);
    let owned = |all: Vec<&str>| all.into_iter().map(str::to_owned).collect();
    let filtered = (some(), some()).prop_map(move |(allow, deny)| Filtered {
        allow_hosts: owned(allow),
        deny_hosts: owned(deny),
    });
    prop_oneof![1 => Just(Off), 1 => Just(Open), 8 => filtered]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_network_is_as_the_model_has_it(a in policy(), b in policy()) {
        let both = a.and(&b);
        let mut covers = !(b == Open && a != Open);
        for host in hosts() {
            let (in_a, in_b) = (modelled(&a, &host), modelled(&b, &host));
            prop_assert_eq!(modelled(&both, &host), in_a && in_b, "{}: {:?}", host, both);
            covers &= in_a || !in_b;
        }
        prop_assert_eq!(a.covers(&b), covers);
        prop_assert_eq!(&both, &b.and(&a));
        prop_assert!(a.covers(&both) && b.covers(&both));
    }
}
