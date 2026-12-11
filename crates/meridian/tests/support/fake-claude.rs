#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    use serde_json::{Value, json};
    use std::{
        io::{self, BufRead, Write},
        time::Duration,
    };

    let args: Vec<String> = std::env::args().collect();
    let session = args
        .windows(2)
        .find(|pair| pair[0] == "--session-id")
        .map(|pair| &pair[1])
        .unwrap();
    let fixture: Vec<Value> =
        include_str!("../../../meridian-harness/tests/fixtures/claude/deny/log.txt")
            .lines()
            .filter_map(|line| line.strip_prefix("< "))
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
    let mut stdout = io::stdout().lock();
    let mut emit = |mut row: Value| -> io::Result<()> {
        row["session_id"] = json!(session);
        serde_json::to_writer(&mut stdout, &row)?;
        stdout.write_all(b"\n")?;
        stdout.flush()
    };
    let mut stdin = io::stdin().lock().lines().map(|line| -> io::Result<_> {
        let line = line?;
        if let Some(path) = std::env::var_os("FAKE_CLAUDE_READS") {
            let mut reads = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            writeln!(reads, "{line}")?;
        }
        Ok(line)
    });
    let gate = |phase| {
        if std::env::var("FAKE_CLAUDE_GATE").as_deref() == Ok(phase) {
            while std::path::Path::new("gate").exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    if std::env::var("FAKE_CLAUDE_MODE").as_deref() == Ok("ignore_stdin") {
        loop {
            std::thread::park();
        }
    }
    let Some(input) = stdin.next().transpose()? else {
        return Ok(());
    };
    let input: Value = serde_json::from_str(&input)?;
    let uuid = &input["uuid"];
    assert!(uuid.is_string() && input["type"] == "user");
    let mode = std::env::var("FAKE_CLAUDE_MODE").unwrap_or_else(|_| {
        input["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    });
    let delay = Duration::from_millis(
        std::env::var("FAKE_CLAUDE_DELAY_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .unwrap_or(300),
    );
    if mode == "exit_before_queued" {
        return Ok(());
    }
    if mode == "slow" {
        std::thread::sleep(delay);
    }
    gate("queued");
    for state in ["queued", "started"] {
        let mut row = fixture
            .iter()
            .find(|r| r["type"] == "command_lifecycle" && r["state"] == state)
            .unwrap()
            .clone();
        row["command_uuid"] = uuid.clone();
        emit(row)?;
    }
    if mode == "burst" {
        std::fs::write("burst-started", b"")?;
        let padding = "z".repeat(1024);
        for seq in 0..2048 {
            emit(json!({"type":"matrix_burst", "seq":seq, "padding":padding}))?;
        }
        std::fs::write("burst-finished", b"")?;
    }
    if matches!(mode.as_str(), "ask" | "late_answer") {
        let ask = fixture
            .iter()
            .find(|r| r["type"] == "control_request")
            .unwrap();
        emit(ask.clone())?;
        if mode == "late_answer" {
            gate("withdraw_ask");
            emit(json!({"type": "control_cancel_request", "request_id": ask["request_id"]}))?;
        }
        let Some(line) = stdin.next().transpose()? else {
            return Ok(());
        };
        let answer: Value = serde_json::from_str(&line)?;
        assert_eq!(answer["response"]["request_id"], ask["request_id"]);
        gate("tool_result");
        let row = fixture.iter().find(|r| r["type"] == "user").unwrap();
        emit(row.clone())?;
    }
    let mut text = fixture
        .iter()
        .find(|r| r["type"] == "assistant" && r["message"]["content"][0]["type"] == "text")
        .unwrap()
        .clone();
    text["message"]["content"][0]["text"] = json!("pineapple");
    emit(text)?;
    gate("result");
    if mode == "exit_mid_turn" {
        std::process::exit(23);
    }
    if mode == "slow" {
        std::thread::sleep(delay);
    }
    let mut result = fixture
        .iter()
        .find(|r| r["type"] == "result")
        .unwrap()
        .clone();
    result["result"] = json!("pineapple");
    result["user_message_uuids"] = json!([uuid]);
    emit(result)?;
    let mut completed = fixture
        .iter()
        .find(|r| r["type"] == "command_lifecycle" && r["state"] == "completed")
        .unwrap()
        .clone();
    completed["command_uuid"] = uuid.clone();
    emit(completed)?;
    if mode == "exit_after_result" {
        return Ok(());
    }
    if let Some(line) = stdin.next() {
        let extra: Value = serde_json::from_str(&line?)?;
        assert_eq!(extra["request"]["subtype"], "interrupt");
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() {}
