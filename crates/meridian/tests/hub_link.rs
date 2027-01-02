//! Homes with real daemons at a real `hub serve`, as their owners use them: killed at every step, copied, lied to
//! and drained.

#[path = "support/home.rs"]
mod home;
#[path = "support/machines.rs"]
mod machines;
#[path = "support/hub.rs"]
mod serving;

use home::{Home, LIMIT, Lines, output_of};
use machines::{Relay, call_it, machine};
use meridian::hub::frame::{HubFrame, MachineFrame, Named, Names, Peer, Status, Tombstone};
use meridian::hub::keys::{Identity, Kind, Nonce, Session, SigningKey, Token};
use meridian::hub::socket;
use meridian::{ShimLock, service, transport};
use serde_json::{Value, json};
use serving::Hub;
use std::io::Write;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::{LocalSet, spawn_local};

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

/// But not that agents end at a logout, which is so in some of the sessions that these tests can run in.
fn problem_codes(status: &Value) -> Vec<&str> {
    let problems = status["problems"].as_array().unwrap().iter();
    let codes = problems.map(|it| it["code"].as_str().unwrap());
    codes.filter(|it| *it != "ends_at_logout").collect()
}

#[test]
fn a_join_killed_at_any_moment_is_finished_by_the_same_command() {
    let mut kills = [0; 4];
    for round in 0.. {
        // Of its own, or it names all the machines from before too.
        let hub = Hub::start();
        let relay = Relay::start(&hub, round);
        let url = &relay.url;
        let home = machine(&format!("m{round}"));
        // For one machine: another key would be another machine, and refused.
        let token = hub.token(&[]).text();
        let id = home.id();
        let mut join = home.command(&["hub", "join", url, "--token", &token, "--no-service"]);
        let mut join = join
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = home.daemon();
        // Once one gets to its end, there has been a kill at every step before that.
        let begun = Instant::now();
        let is_done = loop {
            if relay.held.recv_timeout(Duration::from_millis(5)).is_ok() {
                break false;
            }
            if let Some(ended) = join.try_wait().unwrap() {
                assert!(ended.success(), "it failed after {round} pieces");
                break true;
            }
            assert!(begun.elapsed() < LIMIT, "it hangs after {round} pieces");
        };
        if is_done {
            break;
        }
        join.kill().unwrap();
        home::kill(daemon);
        output_of(join);

        let key = std::fs::read(home.file("hub/device.key")).ok();
        let key: Option<Value> = key.map(|it| serde_json::from_slice(&it).unwrap());
        let steps = [
            key.is_some(),
            hub.file(&id).exists(),
            key.as_ref()
                .is_some_and(|it| it["hub"]["url"] == json!(url)),
        ];
        let done = steps.iter().filter(|it| **it).count();
        assert!(
            steps[..done].iter().all(|it| *it),
            "out of order: {steps:?}"
        );
        kills[done] += 1;
        relay.let_all_pass();
        let status = home.hub(&["join", url, "--token", &token, "--no-service"]);
        assert_eq!(status["connection"], "connected", "{status}");
        if let Some(key) = key {
            let now = std::fs::read(home.file("hub/device.key")).unwrap();
            let now: Value = serde_json::from_slice(&now).unwrap();
            assert_eq!(key["private_key"], now["private_key"]);
        }
        let record = std::fs::read_to_string(hub.file(&id)).unwrap();
        let record: Value = serde_json::from_str(&record).unwrap();
        let identity: Identity = serde_json::from_value(record["identity"].clone()).unwrap();
        assert_eq!(identity.fingerprint().to_string(), home.fingerprint());
        assert!(!home.file("config.toml").exists());
    }
    println!(
        "[HUB] kills before there was a key, with one, once enrolled, once in the hub: {kills:?}"
    );
    assert!(kills.iter().all(|it| *it > 0), "{kills:?}");
}

#[test]
fn trusted_machines_reach_each_other_through_a_hub() {
    for mut hub in [Hub::start(), Hub::start_with_tls()] {
        let url = hub.url();
        let [laptop, desk, other] = ["laptop", "desk", "other"].map(machine);
        let ca = serving::certificate();
        let desk_id = desk.id();
        for home in [&laptop, &desk, &other] {
            let token = hub.token(&[]).text();
            let mut join = vec!["join", &url, "--token", &token, "--no-service"];
            if url.starts_with("wss") {
                join.extend(["--ca-cert", ca.to_str().unwrap()]);
            }
            assert_eq!(home.hub(&join)["connection"], "connected");
        }
        laptop.trust(&desk);
        other.trust(&desk);
        // Only one of the two trusts the other.
        assert_eq!(laptop.ping("desk").unwrap_err(), "machine_unreachable");
        desk.trust(&laptop);
        assert_eq!(laptop.ping("desk"), Ok(()));
        assert_eq!(desk.ping(&laptop.id()), Ok(()));
        assert_eq!(other.ping("desk").unwrap_err(), "machine_unreachable");
        assert!(laptop.ping("other").is_err());

        // The moment after it has come back, and after this one has, and the hub.
        desk.kill_daemon();
        desk.status();
        assert_eq!(laptop.ping("desk"), Ok(()));
        laptop.kill_daemon();
        laptop.status();
        assert_eq!(laptop.ping("desk"), Ok(()));
        hub.restart();
        laptop.until(&["status"], |it| it["connection"] == "connected");
        desk.until(&["status"], |it| it["connection"] == "connected");
        assert_eq!(laptop.ping("desk"), Ok(()));

        desk.hub(&["trust", "--remove", "laptop"]);
        assert_eq!(laptop.ping("desk").unwrap_err(), "machine_unreachable");
        // It has another key now, though the hub shows the right one.
        let wrong = laptop.fingerprint();
        let path = laptop.file("hub/trusted-peers.json");
        let trusted = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, trusted.replace(&desk.fingerprint(), &wrong)).unwrap();
        desk.trust(&laptop);
        assert_eq!(laptop.ping("desk").unwrap_err(), "machine_unproven");
        std::fs::write(&path, trusted).unwrap();

        // It has left, which nobody waits for.
        desk.hub(&["leave"]);
        laptop.sees(&desk_id, |it| it["presence"] == "left");
        let begun = Instant::now();
        laptop.ping("desk").unwrap_err();
        assert!(begun.elapsed() < Duration::from_secs(2), "{begun:?}");
    }
}

#[test]
fn a_hub_that_goes_away_is_dialed_again_and_slows_nothing() {
    let mut hub = Hub::start();
    let home = machine("laptop");
    home.join(&hub);
    // Without anyone asking for it.
    hub.restart();
    home.until(&["status"], |it| it["connection"] == "connected");
    hub.kill();
    let status = home.until(&["status"], |it| it["connection"] == "waiting");
    assert_eq!(problem_codes(&status), ["unreachable"]);
    home.kill_daemon();
    let begun = Instant::now();
    home.refusal(&["spawn", "show", "p1"]);
    assert!(begun.elapsed() < Duration::from_secs(3), "{begun:?}");
    home.until(&["status"], |it| it["connection"] == "waiting");
    let output = home.output(&["hub", "reconnect"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    hub.restart();
    assert_eq!(home.hub(&["reconnect"])["connection"], "connected");
}

#[test]
fn the_daemon_follows_its_configuration() {
    let hub = Hub::start();
    let (laptop, desk) = (machine("laptop"), machine("desk"));
    laptop.join(&hub);
    desk.join(&hub);
    let id = laptop.id();
    let path = laptop.file("config.toml");
    // Only the other machine is asked, so the daemon has to look by itself.
    std::fs::write(&path, "[hub]\ntags = [\"gpu\"]\n").unwrap();
    desk.sees(&id, |it| it["tags"] == json!(["gpu"]));
    std::fs::write(&path, "[hub]\ntags = [").unwrap();
    let status = laptop.status();
    assert_eq!(status["connection"], "connected");
    assert_eq!(problem_codes(&status), ["config_invalid"]);
    std::fs::write(&path, "[hub]\ntags = [\"\\u001b[2J\"]\n").unwrap();
    let status = laptop.status();
    assert_eq!(status["connection"], "connected");
    assert_eq!(problem_codes(&status), ["config_invalid"]);
    std::fs::write(&path, "[hub]\ntags = [\"arm\"]\n").unwrap();
    desk.sees(&id, |it| it["tags"] == json!(["arm"]));
    assert!(problem_codes(&laptop.status()).is_empty());
}

/// A home with this one's files, whose daemon doesn't run yet.
fn copied(home: &Home) -> Home {
    let copy = Home::new();
    // Meridian makes the directory that is its user's alone, in each system's way.
    copy.hub(&["drain"]);
    copy.hub(&["drain", "--cancel"]);
    copy.kill_daemon();
    for name in ["machine.json", "hub/device.key"] {
        std::fs::copy(home.file(name), copy.file(name)).unwrap();
    }
    copy
}

/// The original is off, as it is while its home is copied.
#[test]
fn a_copy_that_leaves_first_locks_nobody_out() {
    let hub = Hub::start();
    let (laptop, desk) = (machine("laptop"), machine("desk"));
    laptop.join(&hub);
    desk.join(&hub);
    desk.trust(&laptop);
    let (id, fingerprint) = (laptop.id(), laptop.fingerprint());
    laptop.kill_daemon();
    let copy = copied(&laptop);
    let left = copy.hub(&["leave"]);
    assert_eq!(left["machine_id"], id, "{left}");
    assert_eq!(left["hub_not_told"], Value::Null, "{left}");
    desk.sees(&id, |it| it["presence"] == "left");
    let status = laptop.until(&["status"], |it| it["connection"] == "connected");
    assert_eq!(
        (&status["machine_id"], &status["fingerprint"]),
        (&json!(id), &json!(fingerprint))
    );
    let row = desk.sees(&id, |it| it["presence"] == "online");
    assert_eq!(
        (&row["trusted"], &row["problem"]),
        (&json!(true), &Value::Null)
    );
    std::fs::remove_file(copy.file("machine.json")).unwrap();
    copy.join(&hub);
    assert_ne!(copy.id(), id);
    assert_eq!(laptop.status()["connection"], "connected");
}

#[test]
fn a_copied_home_is_shut_out_until_it_is_a_machine_of_its_own() {
    let hub = Hub::start();
    let laptop = machine("laptop");
    laptop.join(&hub);
    let copy = copied(&laptop);
    // Each drives the other out, until the hub has seen enough.
    let begun = Instant::now();
    loop {
        assert!(begun.elapsed() < LIMIT);
        copy.output(&["hub", "reconnect"]);
        laptop.output(&["hub", "reconnect"]);
        if problem_codes(&laptop.status()) == ["duplicate_machine"] {
            break;
        }
    }
    copy.output(&["hub", "reconnect"]);
    assert_eq!(problem_codes(&copy.status()), ["duplicate_machine"]);
    let next = &laptop.status()["problems"][0]["next_step"];
    let unquarantine = format!("hub unquarantine {}`", laptop.id());
    assert!(next.as_str().unwrap().contains(&unquarantine), "{next}");
    copy.hub(&["leave"]);
    hub.admin(&["unquarantine", "laptop"]);
    // Nobody asks it to.
    let begun = Instant::now();
    laptop.until(&["status"], |it| it["connection"] == "connected");
    assert!(begun.elapsed() < Duration::from_secs(31), "{begun:?}");
    std::fs::remove_file(copy.file("machine.json")).unwrap();
    copy.join(&hub);
    assert_ne!(copy.id(), laptop.id());
    assert_eq!(laptop.status()["connection"], "connected");
}

/// Whatever a machine did not get into it can't leave, and a key that nobody took in is no trace of it.
#[test]
fn a_refused_join_leaves_nothing_to_leave() {
    let hub = Hub::start();
    let home = machine("laptop");
    let url = hub.url();
    let made_up = Token::generate(hub.id).text();
    let join = |token: &str, url: &str| {
        let output = home.output(&[
            "hub",
            "join",
            url,
            "--token",
            token,
            "--no-service",
            "--json",
        ]);
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        answer["error"]["code"].as_str().unwrap().to_owned()
    };
    assert_eq!(join(&made_up, &url), "token_unknown");
    assert_eq!(join(&made_up, "ws://127.0.0.1:1"), "unreachable");
    assert_eq!(join(&made_up, "ws://192.0.2.1:1"), "bad_address");
    let tls = url.replace("ws://", "wss://");
    let missing = home.file("missing.pem");
    let missing = ["--ca-cert", missing.to_str().unwrap()];
    let args = [
        &["hub", "join", &tls, "--token", &made_up, "--json"][..],
        &missing,
    ]
    .concat();
    let said = home::text(&home.output(&args).stdout);
    assert!(said.contains(r#""code":"bad_ca_cert""#), "{said}");
    assert!(!home.file("hub/device.key").exists());
    let status = home.status();
    assert_eq!(status["fingerprint"], Value::Null, "{status}");
    assert_eq!(problem_codes(&status), [""; 0]);
    assert_eq!(home.hub(&["leave"])["was_joined"], json!(false));

    // A key alone is no membership, as when a join was cut off.
    home.join(&hub);
    let path = home.file("hub/device.key");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file.as_object_mut().unwrap().remove("hub");
    std::fs::write(&path, file.to_string()).unwrap();
    let status = home.until(&["status"], |it| it["connection"] == "not_joined");
    assert_eq!(status["fingerprint"], Value::Null, "{status}");
    assert_eq!(problem_codes(&status), [""; 0]);
    assert_eq!(home.hub(&["leave"])["was_joined"], json!(false));
}

#[test]
fn a_token_is_read_from_standard_input() {
    let hub = Hub::start();
    let home = machine("laptop");
    let url = hub.url();
    let refused = home.hub_refusal(&["join", &url]);
    assert!(refused.contains("needs a token"), "{refused}");
    let mut join = home.command(&["hub", "join", &url, "--no-service"]);
    let join = join.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut join = join.stderr(Stdio::piped()).spawn().unwrap();
    let line = format!("{}\n", hub.token(&[]).text());
    join.stdin
        .take()
        .unwrap()
        .write_all(line.as_bytes())
        .unwrap();
    let joined = output_of(join);
    assert!(joined.status.success(), "{joined:?}");
    assert_eq!(home.status()["connection"], "connected");
}

/// As after a copy, where only the daemon looks at this directory, and a person hears of it from a command.
#[cfg(unix)]
#[test]
fn whoever_asks_learns_why_the_daemon_wont_start() {
    use std::os::unix::fs::PermissionsExt;
    let home = machine("laptop");
    home.status();
    home.run(&["daemon", "stop"]);
    let open = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(home.state(), open).unwrap();
    let refused = home.hub_refusal(&["status"]);
    let whole = std::fs::canonicalize(home.root.path()).unwrap();
    let repair = format!("chmod -R go= '{}'", whole.display());
    assert!(
        refused.contains("restored") && refused.contains(&repair),
        "{refused}"
    );
    let done = std::process::Command::new("sh")
        .args(["-c", &repair])
        .status();
    assert!(done.unwrap().success());
    home.status();
}

#[test]
fn a_revoked_machine_comes_back_with_a_key_that_nobody_trusts_yet() {
    let hub = Hub::start();
    let (laptop, desk) = (machine("laptop"), machine("desk"));
    laptop.join(&hub);
    desk.join(&hub);
    laptop.trust(&desk);
    let (id, old) = (desk.id(), desk.fingerprint());
    hub.admin(&["revoke", "desk"]);
    let status = desk.until(&["status"], |it| it["connection"] == "waiting");
    assert_eq!(problem_codes(&status), ["revoked"]);
    laptop.sees(&id, |it| {
        it["presence"] == "revoked" && it["trusted"] == true
    });
    // One that no hub takes doesn't cost it the key that it has.
    let (url, made_up) = (hub.url(), Token::generate(hub.id).text());
    desk.hub_refusal(&["join", &url, "--token", &made_up]);
    assert_eq!(desk.fingerprint(), old);
    let status = desk.join(&hub);
    assert_eq!(problem_codes(&status), ["key_replaced"]);
    let new = desk.fingerprint();
    assert_eq!(desk.id(), id);
    assert_ne!(new, old);

    let row = laptop.sees(&id, |it| it["problem"]["code"] == "key_changed");
    assert_eq!(
        (&row["name"], &row["fingerprint"]),
        (&json!("desk"), &json!(old))
    );
    assert_eq!(problem_codes(&laptop.status()), ["key_changed"]);
    laptop.hub(&["trust", "--all"]);
    let refused = laptop.hub_refusal(&["trust", "desk", "--fingerprint", &new]);
    assert!(refused.contains("--replace"), "{refused}");
    laptop.hub_refusal(&[
        "trust",
        "--replace",
        "desk",
        "--fingerprint",
        &"0".repeat(64),
    ]);
    assert_eq!(laptop.sees(&id, |_| true)["fingerprint"], json!(old));
    laptop.hub(&["trust", "--replace", "desk", "--fingerprint", &new]);
    assert_eq!(laptop.sees(&id, |_| true)["problem"], Value::Null);

    // It leaves by itself, and is the same machine when it is back.
    desk.hub(&["leave"]);
    laptop.sees(&id, |it| it["presence"] == "left");
    assert_eq!(problem_codes(&desk.join(&hub)), [""; 0]);
    let row = laptop.sees(&id, |it| it["presence"] == "online");
    assert_eq!(
        (&row["fingerprint"], &row["problem"]),
        (&json!(new), &Value::Null)
    );

    // Without its key it isn't, until the hub's owner says so.
    desk.hub(&["leave"]);
    std::fs::remove_file(desk.file("hub/device.key")).unwrap();
    let token = hub.token(&[]);
    let refused = desk.hub_refusal(&["join", &url, "--token", &token.text()]);
    assert!(refused.contains(&format!("hub revoke {id}`")), "{refused}");
    assert!(!desk.file("hub/device.key").exists());
    hub.admin(&["revoke", &id]);
    desk.join_with(&url, &token);
    assert_eq!(desk.id(), id);
    laptop.sees(&id, |it| it["problem"]["code"] == "key_changed");

    drop(hub);
    laptop.hub(&["trust", "--replace", "desk", "--fingerprint", &old]);
    let before = std::fs::read(laptop.file("machine.json")).unwrap();
    let left = laptop.hub(&["leave"]);
    assert_eq!(left["machine_id"], json!(laptop.id()));
    assert_ne!(left["hub_not_told"], Value::Null);
    let after = std::fs::read(laptop.file("machine.json")).unwrap();
    assert_eq!(before, after);
    assert_eq!(laptop.status()["trusted"], 1);
    laptop.hub(&["trust", "--remove", "desk"]);
    assert_eq!(laptop.status()["trusted"], 0);
}

#[test]
fn two_machines_that_want_one_name_get_two() {
    let hub = Hub::start();
    let (first, second) = (machine("laptop"), machine("laptop"));
    assert_eq!(first.join(&hub)["name"], "laptop");
    let status = second.join(&hub);
    assert_eq!(status["name"], "laptop-2");
    assert_eq!(problem_codes(&status), ["name_conflict"]);
    second.trust(&first);
    first.trust(&second);
    let row = first.sees(&second.id(), |_| true);
    assert_eq!(row["name"], "laptop-2");
    assert_eq!(first.ping("laptop-2"), Ok(()));
    // What the hub calls this machine means nothing here, and its own name may be that of either.
    for (name, says) in [
        ("laptop-2", "only what the hub calls this machine"),
        ("laptop", &*first.id()),
    ] {
        let why = second.refusal(&["spawn", "show", "p1", "--machine", name]);
        assert!(why.contains(says) && why.contains(&second.id()), "{why}");
    }
    assert_eq!(second.ping(&first.id()), Ok(()));
    // It is trusted under the name that was approved, whatever it is called later.
    call_it(&second, "desk");
    assert_eq!(second.hub(&["reconnect"])["name"], "desk");
    let row = first.sees(&second.id(), |it| it["hub_name"] == "desk");
    assert_eq!(row["name"], "laptop-2");
}

#[test]
fn a_draining_machine_starts_nothing_until_its_owner_says_so() {
    let hub = Hub::start();
    let (home, other) = (machine("laptop"), machine("desk"));
    home.join(&hub);
    other.join(&hub);
    let id = home.id();
    let spawn = |hold: &str| {
        let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
        args.extend(["--prompt", "work", "--arg", "--hold-ms", "--arg", hold]);
        args.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let run = |args: &[String]| home.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let refusal =
        |args: &[String]| home.refusal(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let ended = run(&spawn("0"));
    home.end(&ended);
    // In each execution it starts a spawn of its own.
    let own = json!([
        "spawn",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "below"
    ]);
    let mut starts_another = spawn("4000");
    starts_another
        .extend(["--arg", "--run-meridian", "--arg", &own.to_string()].map(str::to_owned));
    let running = run(&starts_another);
    home.wait_until(&running, |it| it.unfinished_text.contains("echo: below"));
    home.until(&["status"], |it| it["running"] == 1);

    let status = home.hub(&["drain", "--retire-at", "2h"]);
    assert_eq!(
        (&status["admission"], &status["running"]),
        (&json!("draining"), &json!(1))
    );
    let is_draining = |refused: String| assert!(refused.contains("machine_draining"), "{refused}");
    is_draining(refusal(&spawn("0")));
    let asked = home.output(&["message", &ended, "again", "--json"]);
    let answer: Value = serde_json::from_slice(&asked.stdout).unwrap();
    assert_eq!(answer["error"]["code"], "machine_draining", "{answer}");
    is_draining(home.refusal(&["spawn", "--continue", &ended, "--prompt", "again"]));
    is_draining(home.refusal(&["chat", "--harness", "fake", "--program", AGENT]));
    // Mars isn't asked about an agent that can't be started anyway.
    is_draining(home.refusal(&["spawn", "--agent", "anyone", "--prompt", "work"]));
    is_draining(home.refusal(&["chat", "--agent", "anyone"]));
    // It would start by the new settings next time, but there is none.
    home.run(&["config", "reload", "--force"]);
    is_draining(home.refusal(&["message", &ended, "again"]));
    for looks in [
        &["live"][..],
        &["spawn", "list"],
        &["standing"],
        &["work", "list"],
    ] {
        home.run(looks);
    }
    assert_eq!(home.status()["running"], 1, "looking starts nothing");
    home.run(&["message", &running, "one more", "--may-join", "false"]);
    let row = other.sees(&id, |it| it["admission"] == "draining");
    assert!(row["retire_at"].is_u64(), "{row}");

    home.kill_daemon();
    assert_eq!(home.status()["admission"], "draining");
    let done = home.end(&running);
    assert!(done.report.contains("one more"), "{}", done.report);
    is_draining(done.report);
    home.until(&["status"], |it| it["admission"] == "drained");
    other.sees(&id, |it| it["admission"] == "drained");
    home.kill_daemon();
    assert_eq!(home.status()["admission"], "drained");
    is_draining(refusal(&spawn("0")));

    std::fs::write(home.file("hub/drain.json"), "{").unwrap();
    let refused = refusal(&spawn("0"));
    assert!(refused.contains("drain.json"), "{refused}");
    assert_eq!(home.hub(&["drain", "--cancel"])["admission"], "accepting");
    home.end(&run(&spawn("0")));
}

/// A hub that lets everyone in and tells them what it likes.
fn lying_hub(frames: Vec<HubFrame>) -> (String, Token) {
    let (url, token, _) = late_hub(frames);
    (url, token)
}

/// Each machine that came to connect or to leave, and leave for the hub to answer one that leaves.
struct Late {
    came: Receiver<&'static str>,
    may_answer: Arc<Semaphore>,
    /// For what it says later to whoever is connected.
    may_go_on: Arc<Semaphore>,
}

fn late_hub(frames: Vec<HubFrame>) -> (String, Token, Late) {
    hub_calling(None, frames, Vec::new())
}

/// It calls every machine so, or as each of them wants.
fn hub_calling(
    called: Option<&'static str>,
    frames: Vec<HubFrame>,
    later: Vec<HubFrame>,
) -> (String, Token, Late) {
    let (say, came) = channel();
    let [may_answer, may_go_on] = [(); 2].map(|()| Arc::new(Semaphore::new(0)));
    let late = Late {
        came,
        may_answer: may_answer.clone(),
        may_go_on: may_go_on.clone(),
    };
    let key = Arc::new(SigningKey::generate());
    let token = Token::generate(key.hub_id());
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().build().unwrap();
        LocalSet::new().block_on(&runtime, async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            sender.send(listener.local_addr().unwrap()).unwrap();
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let late = (say.clone(), may_answer.clone());
                let later = (may_go_on.clone(), later.clone());
                spawn_local(lie(tcp, key.clone(), frames.clone(), called, late, later));
            }
        });
    });
    (format!("ws://{}", receiver.recv().unwrap()), token, late)
}

async fn lie(
    tcp: tokio::net::TcpStream,
    key: Arc<SigningKey>,
    frames: Vec<HubFrame>,
    called: Option<&str>,
    (say, may_answer): (Sender<&'static str>, Arc<Semaphore>),
    (may_go_on, later): (Arc<Semaphore>, Vec<HubFrame>),
) {
    let mut socket = socket::accept(tcp, None).await.unwrap();
    let Ok(MachineFrame::Open {
        protocol_version,
        nonce,
        ..
    }) = socket.receiver.receive().await
    else {
        return;
    };
    let session = Session {
        hub_id: key.hub_id(),
        machine_nonce: nonce,
        hub_nonce: Nonce::random(),
        protocol_version,
    };
    let challenge = HubFrame::Challenge {
        protocol_version,
        build: "test".to_owned(),
        hub_key: key.verify_key().clone(),
        nonce: session.hub_nonce.clone(),
        sig: session.sign_challenge(&key),
    };
    socket.sender.send(&challenge).await.unwrap();
    let named = |names: Names| Named {
        name: names.name,
        name_conflict: None,
    };
    match socket.receiver.receive().await {
        Ok(MachineFrame::Enroll { names, .. }) => {
            let enrolled = HubFrame::Enrolled(named(names));
            socket.sender.send(&enrolled).await.unwrap();
        }
        Ok(MachineFrame::Leave { .. }) => {
            // Nobody listens any more when the test doesn't care.
            if say.send("leave").is_ok() {
                may_answer.acquire().await.unwrap().forget();
                socket.sender.send(&HubFrame::Left).await.unwrap();
            }
        }
        Ok(MachineFrame::Hello { mut names, .. }) => {
            let _ = say.send("hello");
            if let Some(called) = called {
                called.clone_into(&mut names.name);
            }
            let welcome = HubFrame::Welcome(named(names));
            socket.sender.send(&welcome).await.unwrap();
            for frame in &frames {
                socket.sender.send(frame).await.unwrap();
            }
            let (sender, receiver) = (&mut socket.sender, &mut socket.receiver);
            let go_on = async {
                may_go_on.acquire().await.unwrap().forget();
                for frame in &later {
                    sender.send(frame).await.unwrap();
                }
                std::future::pending().await
            };
            let listen = async { while receiver.receive::<MachineFrame>().await.is_ok() {} };
            tokio::select! {
                () = go_on => {}
                () = listen => {}
            }
        }
        _ => {}
    }
}

fn peer(identity: Identity, name: &str) -> HubFrame {
    HubFrame::Peer(Box::new(Peer {
        identity,
        names: Names {
            name: name.to_owned(),
            was: Vec::new(),
        },
        online: true,
        connection: None,
        seen_ago: None,
        status: Status::default(),
    }))
}

/// Whom a name means is on this machine's disk.
#[test]
fn a_hub_that_calls_this_machine_by_anothers_name_has_nothing_done_here() {
    let hub = Hub::start();
    let (laptop, desk) = (machine("laptop"), machine("desk"));
    laptop.join(&hub);
    desk.join(&hub);
    laptop.trust(&desk);
    laptop.hub(&["leave"]);
    let (url, token, _) = hub_calling(Some("desk"), vec![HubFrame::PeersEnd], Vec::new());
    assert_eq!(laptop.join_with(&url, &token)["name"], "desk");
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", "x", "--arg", "--hold-ms", "--arg", "600000"]);
    assert_eq!(laptop.run(&args), "p1");
    laptop.wait_until("p1", |it| !it.unfinished_text.is_empty());
    laptop.refusal(&["spawn", "cancel", "desk/p1"]);
    assert_eq!(laptop.show("p1").status, meridian::wire::Status::Running);
    let place = [
        "--machine",
        "desk",
        "--task-dir",
        laptop.work.path().to_str().unwrap(),
    ];
    laptop.refusal(&[&args[..], &place].concat());
    let list = laptop.json(&["live", "--global", "--local"]);
    assert_eq!(list["spawns"].as_array().unwrap().len(), 1, "{list}");
}

#[test]
fn a_lying_hub_changes_no_name_and_no_key() {
    let hub = Hub::start();
    let (laptop, desk) = (machine("laptop"), machine("desk"));
    laptop.join(&hub);
    desk.join(&hub);
    laptop.trust(&desk);
    let (desk_id, fingerprint) = (desk.id(), desk.fingerprint());
    let record = std::fs::read(hub.file(&desk_id)).unwrap();
    let record: Value = serde_json::from_slice(&record).unwrap();
    let desk_identity: Identity = serde_json::from_value(record["identity"].clone()).unwrap();
    let before = std::fs::read(laptop.file("hub/trusted-peers.json")).unwrap();
    laptop.hub(&["leave"]);

    let key = SigningKey::generate();
    let sign = |id: &str| Identity::sign(&key, id, Kind::Machine);
    let (posing, forged, honest) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc");
    let mut altered = sign(forged);
    altered.kind = Kind::Sandbox;
    let (url, token) = lying_hub(vec![
        // Another key for the trusted machine, and its name for another machine.
        peer(sign(&desk_id), "desk"),
        peer(sign(posing), "desk"),
        peer(altered, "box"),
        peer(sign(honest), "laptop"),
        HubFrame::PeersEnd,
    ]);
    laptop.join_with(&url, &token);
    let row = laptop.sees(&desk_id, |it| it["problem"]["code"] == "key_changed");
    assert_eq!(
        (&row["name"], &row["fingerprint"]),
        (&json!("desk"), &json!(fingerprint))
    );
    // The last has this machine's own name.
    for id in [posing, honest] {
        let row = laptop.sees(id, |it| it["problem"]["code"] == "name_taken");
        assert_eq!(row["name"], Value::Null, "{row}");
    }
    laptop.sees(forged, |it| it["problem"]["code"] == "bad_record");
    let trusted = laptop.hub(&["trust", "--all"]);
    assert_eq!(trusted["machines"], json!([]), "{trusted}");
    let shown = sign(posing).fingerprint().to_string();
    laptop.hub_refusal(&["trust", posing, "--fingerprint", &shown]);
    laptop.hub_refusal(&["trust", "desk", "--fingerprint", &shown]);
    laptop.hub_refusal(&["trust", forged, "--fingerprint", &shown]);
    let without_terminal = laptop.hub_refusal(&["trust", "--replace", "desk"]);
    assert!(
        without_terminal.contains("--fingerprint"),
        "{without_terminal}"
    );
    let after = std::fs::read(laptop.file("hub/trusted-peers.json")).unwrap();
    assert_eq!(before, after);
    laptop.hub(&["leave"]);

    // It says that the machine is gone, which ends no trust either.
    let gone = HubFrame::Tombstone(Tombstone {
        machine_id: desk_id.clone(),
        kind: Kind::Machine,
        ago: 1,
        left: false,
    });
    let (url, token) = lying_hub(vec![gone, HubFrame::PeersEnd]);
    laptop.join_with(&url, &token);
    laptop.sees(&desk_id, |it| {
        it["presence"] == "revoked" && it["trusted"] == true
    });
    laptop.hub(&["leave"]);
    let (url, token) = lying_hub(vec![peer(desk_identity, "other"), HubFrame::PeersEnd]);
    laptop.join_with(&url, &token);
    let row = laptop.sees(&desk_id, |it| it["hub_name"] == "other");
    assert_eq!(
        (&row["name"], &row["problem"]),
        (&json!("desk"), &Value::Null)
    );

    let path = laptop.file("hub/trusted-peers.json");
    std::fs::write(&path, &before[..before.len() / 2]).unwrap();
    for args in [
        &["list"][..],
        &["trust", "--all"],
        &["trust", "--remove", "desk"],
    ] {
        let refused = laptop.hub_refusal(args);
        assert!(refused.contains("trusted-peers.json"), "{refused}");
    }
    assert_eq!(
        problem_codes(&laptop.status()),
        ["trusted_peers_unreadable"]
    );
    assert_eq!(std::fs::read(&path).unwrap(), &before[..before.len() / 2]);
}

/// Else a connection with the key that is being given up undoes the leaving at the hub.
#[test]
fn nothing_connects_a_machine_that_is_leaving() {
    let home = machine("laptop");
    let (url, token, late) = late_hub(vec![HubFrame::PeersEnd]);
    home.join_with(&url, &token);
    let start = |args: &[&str]| {
        let mut command = home.command(args);
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    };
    let next = || late.came.recv_timeout(LIMIT).unwrap();
    assert_eq!(next(), "hello");
    let id = home.id();
    let leave = start(&["hub", "leave", "--json"]);
    assert_eq!(next(), "leave");
    let reconnect = start(&["hub", "reconnect"]);
    // Where the file is written before it takes the place of the one that leaving can't change then.
    let in_the_way = home.file("hub/device.key.tmp");
    std::fs::create_dir(&in_the_way).unwrap();
    assert_eq!(home.status()["connection"], "not_joined");
    let came = late.came.recv_timeout(Duration::from_millis(500));
    assert_eq!(came, Err(RecvTimeoutError::Timeout));
    late.may_answer.add_permits(1);
    assert!(!output_of(leave).status.success());
    assert!(output_of(reconnect).status.success());

    // It goes by the file again, which still has the hub.
    home.until(&["status"], |it| it["connection"] == "connected");
    assert!(late.came.try_iter().all(|it| it == "hello"));
    std::fs::remove_dir(&in_the_way).unwrap();
    late.may_answer.add_permits(1);
    let left = home.hub(&["leave"]);
    assert_eq!(
        (&left["machine_id"], &left["hub_not_told"]),
        (&json!(id), &Value::Null)
    );
    assert_eq!(home.status()["connection"], "not_joined");
    assert_eq!(late.came.try_iter().collect::<Vec<_>>(), ["leave"]);
}

/// A hub never forgets one that left, as it may come back.
#[test]
fn however_many_have_left_keep_nobody_out() {
    let left = |id: String| {
        HubFrame::Tombstone(Tombstone {
            machine_id: id,
            kind: Kind::Sandbox,
            ago: 1,
            left: true,
        })
    };
    let peer = |id: &str, name: &str| {
        let identity = Identity::sign(&SigningKey::generate(), id, Kind::Machine);
        peer(identity, name)
    };
    let (gone, desk) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb");
    let mut frames = vec![
        peer(gone, "gone"),
        peer(desk, "desk"),
        left(gone.to_owned()),
    ];
    frames.extend((0..3000).map(|it| left(format!("{it:012x}"))));
    frames.push(HubFrame::PeersEnd);
    let (url, token) = lying_hub(frames);
    let home = machine("laptop");
    home.join_with(&url, &token);
    let list = home.hub(&["list"]);
    let list = list["machines"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["machine_id"], desk);
}

impl Home {
    /// Answered at a terminal, once `before` has been done. Returns the exit code, the answer, and what was asked.
    #[cfg(unix)]
    fn at_terminal(
        &self,
        args: &[&str],
        answers: &str,
        before: impl FnOnce(),
    ) -> (i32, Value, String) {
        use std::fs::File;
        use std::io::Read;
        use std::os::fd::FromRawFd;
        let (mut screen, mut keyboard) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: both are written to, and it takes null for all else.
        let opened = unsafe {
            libc::openpty(
                &raw mut screen,
                &raw mut keyboard,
                none,
                none.cast(),
                none.cast(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: they were just opened, and nobody else has them.
        let [mut screen, keyboard] = [screen, keyboard].map(|it| unsafe { File::from_raw_fd(it) });
        let mut command = self.command(&[args, &["--json"]].concat());
        command
            .stdin(keyboard.try_clone().unwrap())
            .stderr(keyboard)
            .stdout(Stdio::piped());
        let child = command.spawn().unwrap();
        // It has the other end open too.
        drop(command);
        let (mut shown, mut piece) = (Vec::new(), [0; 4096]);
        let mut before = Some(before);
        // At its end the terminal gives an error on Linux and nothing on macOS.
        while let Ok(length @ 1..) = screen.read(&mut piece) {
            shown.extend(&piece[..length]);
            if String::from_utf8_lossy(&shown).contains("Type yes")
                && let Some(before) = before.take()
            {
                before();
                screen.write_all(answers.as_bytes()).unwrap();
            }
        }
        let output = output_of(child);
        let answer = serde_json::from_slice(&output.stdout).unwrap();
        let shown = String::from_utf8(shown).unwrap();
        (output.status.code().unwrap(), answer, shown)
    }
}

/// Whatever the hub makes of its list while the question is open.
#[cfg(unix)]
#[test]
fn trust_all_trusts_what_was_shown_to_a_person_who_says_yes_and_nothing_else() {
    let [changed, renamed, same, new] = ["a", "b", "c", "d"].map(|it| it.repeat(12));
    let twins = ["e", "f"].map(|it| it.repeat(12));
    let sign = |id: &str| Identity::sign(&SigningKey::generate(), id, Kind::Machine);
    let (its, honest) = (sign(&renamed), sign(&same));
    let first = vec![
        peer(sign(&changed), "changed"),
        peer(its.clone(), "renamed"),
        peer(honest.clone(), "same"),
        HubFrame::PeersEnd,
    ];
    let later = vec![
        peer(sign(&changed), "changed"),
        peer(its, "desk"),
        peer(sign(&new), "new"),
        peer(sign(&twins[0]), "twin"),
        peer(sign(&twins[1]), "twin"),
    ];
    let (url, token, late) = hub_calling(None, first, later);
    let home = machine("laptop");
    home.join_with(&url, &token);
    let refused = home.hub_refusal(&["trust", "--all"]);
    assert!(refused.contains("--fingerprint"), "{refused}");
    let all = ["hub", "trust", "--all"];
    // The last is the end of the input.
    for no in ["no\n", "\n", "y\n", "\u{4}"] {
        let (code, answer, asked) = home.at_terminal(&all, no, || {});
        assert_eq!((code, &answer["machines"]), (1, &json!([])), "{no:?}");
        assert_eq!(answer["declined"].as_array().unwrap().len(), 3, "{answer}");
        assert!(asked.contains("WARNING"), "{asked}");
    }
    assert!(!home.file("hub/trusted-peers.json").exists());

    let (code, answer, _) = home.at_terminal(&all, "yes\n", || {
        late.may_go_on.add_permits(1);
        home.sees(&twins[1], |_| true);
    });
    assert_eq!(code, 1, "{answer}");
    let trusted = answer["machines"].as_array().unwrap();
    assert_eq!(trusted.len(), 1, "{answer}");
    assert_eq!(
        (&trusted[0]["machine_id"], &trusted[0]["fingerprint"]),
        (&json!(same), &json!(honest.fingerprint().to_string()))
    );
    assert_eq!(answer["skipped"].as_array().unwrap().len(), 2, "{answer}");
    assert_eq!(home.status()["trusted"], 1);

    // By name, each is answered for on its own, and one that can't be trusted comes before all questions.
    let refused = home.hub_refusal(&["trust", "new", "nobody"]);
    assert!(refused.contains("nobody"), "{refused}");
    let refused = home.hub_refusal(&["trust", &twins[0], &twins[1]]);
    assert!(refused.contains("two machines"), "{refused}");
    let each = ["hub", "trust", "new", "changed"];
    let (code, answer, _) = home.at_terminal(&each, "no\nyes\n", || {});
    assert_eq!(code, 1, "{answer}");
    assert_eq!(answer["declined"][0]["machine_id"], new, "{answer}");
    assert_eq!(answer["machines"][0]["machine_id"], changed, "{answer}");
}

/// Else `trust --all` trusts only some of them, and says that this was all.
#[test]
fn nobody_is_told_of_a_connection_before_all_machines_are_named() {
    let peer = |id: &str, name: &str| {
        let identity = Identity::sign(&SigningKey::generate(), id, Kind::Machine);
        peer(identity, name)
    };
    let machines = vec![peer("aaaaaaaaaaaa", "desk"), peer("bbbbbbbbbbbb", "box")];
    // It says that these are all only once this test lets it.
    let (url, token, late) = hub_calling(None, machines, vec![HubFrame::PeersEnd]);
    let next = || late.came.recv_timeout(LIMIT).unwrap();
    let home = machine("laptop");
    let list = |connection: &str, count: usize| {
        let list = home.hub(&["list"]);
        let machines = list["machines"].as_array().unwrap();
        assert_eq!(
            (&list["connection"], machines.len()),
            (&json!(connection), count),
            "{list}"
        );
    };
    let start = |args: &[&str]| {
        let mut command = home.command(args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    };
    let token = token.text();
    let mut join = start(&["hub", "join", &url, "--token", &token, "--no-service"]);
    assert_eq!(next(), "hello");
    list("connecting", 0);
    assert!(join.try_wait().unwrap().is_none(), "it said that it joined");
    late.may_go_on.add_permits(1);
    assert!(output_of(join).status.success());
    list("connected", 2);

    home.kill_daemon();
    list("connecting", 0);
    assert_eq!(next(), "hello");
    let refused = home.hub_refusal(&["trust", "--all"]);
    assert!(refused.contains("only being made"), "{refused}");
    let mut reconnect = start(&["hub", "reconnect"]);
    // Another connection, in the place of the one that is only being made.
    assert_eq!(next(), "hello");
    list("connecting", 0);
    assert!(
        reconnect.try_wait().unwrap().is_none(),
        "it said that it is there"
    );
    // The hub may still have the one before.
    late.may_go_on.add_permits(2);
    assert!(output_of(reconnect).status.success());
    list("connected", 2);
}

#[test]
fn joining_and_leaving_wait_for_each_other() {
    let home = machine("laptop");
    let opened = transport::Home::open(home.root.path()).unwrap();
    let turn = ShimLock::try_acquire(&opened.run("hub.lock")).unwrap();
    std::fs::write(opened.run("hub.lock"), "someone").unwrap();
    let mut leave = home.command(&["hub", "leave"]);
    let mut leave = leave
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let said = Lines::of(leave.stderr.take().unwrap());
    let said = said.next("its start").unwrap();
    assert!(said.contains("someone"), "{said}");
    assert!(leave.try_wait().unwrap().is_none());
    drop(turn);
    assert!(output_of(leave).status.success());
}

#[test]
fn an_agent_only_looks() {
    let mut hub = Hub::start();
    let home = machine("laptop");
    let desk = machine("desk");
    let status = home.join(&hub);
    desk.join(&hub);
    let token = hub.token(&[]).text();
    let url = hub.url();
    let id = status["machine_id"].as_str().unwrap();
    let print = status["fingerprint"].as_str().unwrap();
    let join = format!("join {url} --token {token}");
    let trust = format!("trust {id} --fingerprint {print}");
    let on_hub = format!("--data-dir {}", hub.data_dir().display());
    let (create, revoke, unquarantine) = (
        format!("token create {on_hub}"),
        format!("revoke {id} {on_hub}"),
        format!("unquarantine {id} {on_hub}"),
    );
    let owners = [
        &create,
        &revoke,
        &unquarantine,
        &join,
        "leave",
        &trust,
        "trust --all",
        "trust --remove x",
        "drain",
        "drain --cancel",
        "reconnect",
    ];
    let run_agent = |commands: &[&str]| {
        let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
        args.extend(["--prompt", "look"]);
        let commands: Vec<_> = commands
            .iter()
            .map(|it| json!(it.split(' ').collect::<Vec<_>>()).to_string())
            .collect();
        for way in ["--run-meridian", "--meridian-tool"] {
            for command in &commands {
                args.extend(["--arg", way, "--arg", command]);
            }
        }
        home.end(&home.run(&args)).report
    };
    let owner_cmds: Vec<String> = owners.iter().map(|it| format!("hub {it}")).collect();
    let owner_refs: Vec<&str> = owner_cmds.iter().map(String::as_str).collect();
    let refused = run_agent(&owner_refs);
    assert_eq!(
        refused.matches("only this machine's owner").count(),
        2 * owners.len(),
        "{refused}"
    );
    let looked = run_agent(&["hub status", "hub list", "hub status --json"]);
    assert_eq!(
        looked.matches("Connected to its hub").count(),
        2,
        "{looked}"
    );
    assert!(looked.contains(r#""connection":"connected""#), "{looked}");
    // An address can hold a password.
    assert!(!looked.contains(&url), "{looked}");
    let after = home.status();
    assert_eq!(after["connected_since"], status["connected_since"]);
    assert_eq!(
        (&after["trusted"], &after["admission"]),
        (&json!(0), &json!("accepting"))
    );
    // When the hub is away, neither hub status nor remote-peer errors may leak the address.
    home.trust(&desk);
    hub.kill();
    home.until(&["status"], |it| it["connection"] == "waiting");
    let away = run_agent(&[
        "hub status",
        "hub status --json",
        "spawn show desk/p1",
        "spawn show desk/p1 --json",
    ]);
    assert!(away.contains("the hub can't be reached"), "{away}");
    assert!(!away.contains(&url), "{away}");
}

/// Where the system keeps no services for this user, it says so in a `[SKIP <system>]` line and joining still works.
#[test]
fn joining_makes_a_service_and_leaving_removes_it() {
    struct Served(transport::Home);
    impl Drop for Served {
        fn drop(&mut self) {
            if let Err(error) = home::in_runtime(service::remove(&self.0)) {
                eprintln!("{} is left: {error}", self.0.service_name());
            }
        }
    }
    let mut hub = Hub::start();
    let home = machine("laptop");
    let served = Served(transport::Home::open(home.root.path()).unwrap());
    let (url, token) = (hub.url(), hub.token(&[]).text());
    let join = ["join", &url, "--token", &token];
    let status = home.hub(&join);
    assert_eq!(status["connection"], "connected", "{status}");
    if status["service"].is_null() {
        assert!(problem_codes(&status).contains(&"no_service"), "{status}");
        println!("[SKIP {}] {}", std::env::consts::OS, status["problems"]);
        home.hub(&["leave"]);
        return;
    }
    assert_eq!(status["service"]["running"], true, "{status}");
    // The token was for one machine, and this is still that one.
    let again = home.hub(&join);
    assert_eq!(again["service"], status["service"]);
    // It comes back without anybody asking.
    hub.restart();
    home.run(&["daemon", "stop"]);
    let status = home.status();
    assert_eq!(status["service"]["running"], true, "{status}");
    let left = home.hub(&["leave"]);
    assert_eq!(left["was_joined"], true, "{left}");
    assert!(left["service_not_removed"].is_null(), "{left}");
    assert!(!served.0.has_service());
    let status = home.status();
    assert!(status["service"].is_null(), "{status}");
    assert_eq!(status["connection"], "not_joined", "{status}");
}
