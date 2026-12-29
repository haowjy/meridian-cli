//! Grants against a plain model: a list, of which the longest entry that a path is in decides.

use meridian::grants::{Grant, Grants};
use meridian_engine::adapter::RootMode::{self, Ro, Rw};
use proptest::prelude::*;
use std::path::{Path, PathBuf};

type List = Vec<(&'static str, RootMode)>;

/// Two checkouts beside each other, one whose name begins like the other's, and what is in them.
const PATHS: [&str; 12] = [
    "/w",
    "/w/root",
    "/w/root/a",
    "/w/root/a/b",
    "/w/root/a/b/c",
    "/w/root/ab",
    "/w/root/d",
    "/w/root-worktree",
    "/w/root-worktree/a",
    "/w/root-worktree/a/b",
    "/x",
    "/x/a",
];

fn grants(list: &List) -> Grants {
    let all = list.iter().map(|(path, mode)| Grant {
        path: PathBuf::from(path),
        mode: *mode,
    });
    Grants::new(all).unwrap()
}

fn modelled(list: &List, path: &str) -> Option<RootMode> {
    let around = list.iter().filter(|(it, _)| {
        path.strip_prefix(it)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    let longest = around.clone().map(|(it, _)| it.len()).max()?;
    let deciding = around.filter(|(it, _)| it.len() == longest);
    deciding.map(|(_, mode)| *mode).min()
}

/// Also below each path, where nothing is named.
fn places() -> impl Iterator<Item = String> {
    let paths = PATHS.iter().map(|it| (*it).to_owned());
    paths.flat_map(|it| [format!("{it}/deeper/still"), it])
}

fn check(a: &List, b: &List) {
    let (of_a, of_b) = (grants(a), grants(b));
    let both = of_a.and(&of_b);
    let mut covers = true;
    let mut is_same = true;
    for place in places() {
        let (in_a, in_b) = (modelled(a, &place), modelled(b, &place));
        let at = Path::new(&place);
        assert_eq!(of_a.mode_at(at), in_a, "{place} in {a:?}");
        // `None` is less than any mode.
        assert_eq!(both.mode_at(at), in_a.min(in_b), "{place}: {a:?}, {b:?}");
        assert_eq!(of_a.read_only().mode_at(at), in_a.map(|_| Ro), "{place}");
        covers &= in_a >= in_b;
        is_same &= in_a == in_b;
    }
    assert_eq!(of_a.covers(&of_b), covers, "{a:?}, {b:?}");
    assert_eq!(of_a == of_b, is_same, "{a:?}, {b:?}");
    assert_eq!(both, of_b.and(&of_a));
    for wider in [&of_a, &of_b] {
        assert!(wider.covers(&both), "{a:?}, {b:?}");
        assert!(wider.covers(&wider.read_only()));
    }
    let written = serde_json::to_string(&both).unwrap();
    assert_eq!(serde_json::from_str::<Grants>(&written).unwrap(), both);
}

/// Each with each, so that every one of them is on either side.
#[test]
fn the_cases_that_the_limits_rest_on() {
    let cases: [List; 9] = [
        vec![],
        vec![("/w/root", Rw)],
        vec![("/w/root", Ro)],
        vec![("/w/root", Rw), ("/w/root/a", Ro)],
        vec![("/w/root", Ro), ("/w/root/a", Rw)],
        vec![("/w/root", Rw), ("/w/root/a", Ro), ("/w/root/a/b", Rw)],
        vec![("/w/root", Rw), ("/w/root", Ro)],
        // A task in a linked worktree: the main checkout is only read.
        vec![("/w/root-worktree", Rw), ("/w/root", Ro)],
        vec![("/w/root-worktree", Rw), ("/w/root", Rw)],
    ];
    for a in &cases {
        for b in &cases {
            check(a, b);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn grants_are_as_the_model_has_them(
        a in prop::collection::vec((prop::sample::select(&PATHS[..]), prop::sample::select(&[Ro, Rw][..])), 0..6),
        b in prop::collection::vec((prop::sample::select(&PATHS[..]), prop::sample::select(&[Ro, Rw][..])), 0..6),
        shared in 0..6_usize,
    ) {
        // Else one hardly ever covers the other.
        let mut b = b;
        b.extend(a.iter().take(shared));
        check(&a, &b);
    }
}

#[test]
fn an_earlier_builds_workspace_is_one_grant() {
    #[derive(serde::Deserialize)]
    struct Limits {
        #[serde(alias = "workspace")]
        grants: Grants,
    }
    let read = |written: &str| serde_json::from_str::<Limits>(written).map(|it| it.grants);
    let workspace = read(r#"{"workspace":"/w/root"}"#).unwrap();
    assert_eq!(workspace, grants(&vec![("/w/root", Rw)]));
    assert_eq!(
        read(r#"{"grants":[{"path":"/w/root","mode":"rw"}]}"#).unwrap(),
        workspace
    );
    // Another spelling is the same bytes too, since starts on other machines are compared by those.
    let spelled = read(r#"{"workspace":"/w//root/"}"#).unwrap();
    assert_eq!(
        serde_json::to_string(&spelled).unwrap(),
        serde_json::to_string(&workspace).unwrap()
    );
    for path in ["", "w", "/w/../x"] {
        assert!(
            read(&format!(r#"{{"workspace":"{path}"}}"#)).is_err(),
            "{path}"
        );
    }
}
