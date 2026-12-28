//! A real `hub serve` in a directory of its own.

use meridian::hub::keys::{HubId, Token};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

fn command(data: &tempfile::TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_meridian-next"));
    command
        .args(args)
        .arg("--json")
        .arg("--data-dir")
        .arg(data.path().join("hub"))
        .stdin(Stdio::null());
    // As the hub's owner runs it, though an agent may run these tests.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().contains("MERIDIAN_") {
            command.env_remove(name);
        }
    }
    command
}

/// The process, killed at the end.
pub struct Process(pub Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Hub {
    data: tempfile::TempDir,
    process: Option<Process>,
    listen: String,
    tls: bool,
    pub id: HubId,
}

impl Hub {
    pub fn start() -> Self {
        Self::start_with(false)
    }

    /// With TLS of its own. Whoever dials it has to trust [`certificate`].
    #[allow(dead_code, reason = "not every test needs it")]
    pub fn start_with_tls() -> Self {
        Self::start_with(true)
    }

    fn start_with(tls: bool) -> Self {
        let data = tempfile::tempdir().unwrap();
        let (process, listen, id) = serve(&data, "127.0.0.1:0", tls);
        Self {
            data,
            process: Some(process),
            listen,
            tls,
            id,
        }
    }

    pub fn kill(&mut self) {
        self.process = None;
    }

    /// In the same place, as the same hub.
    pub fn restart(&mut self) {
        self.kill();
        let (process, listen, id) = serve(&self.data, &self.listen, self.tls);
        assert_eq!((&listen, id), (&self.listen, self.id));
        self.process = Some(process);
    }

    pub fn url(&self) -> String {
        let scheme = if self.tls { "wss" } else { "ws" };
        format!("{scheme}://{}", self.listen)
    }

    pub fn admin(&self, args: &[&str]) -> Value {
        let args: Vec<_> = ["hub"].iter().chain(args).copied().collect();
        let output = command(&self.data, &args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    pub fn token(&self, args: &[&str]) -> Token {
        let args: Vec<_> = ["token", "create"].iter().chain(args).copied().collect();
        Token::parse(self.admin(&args)["token"].as_str().unwrap()).unwrap()
    }

    /// What it has said so far.
    #[allow(dead_code, reason = "not every test reads it")]
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.data.path().join("log")).unwrap()
    }

    #[allow(dead_code, reason = "not every test needs it")]
    pub fn data_dir(&self) -> PathBuf {
        self.data.path().join("hub")
    }

    /// Where it keeps this machine.
    #[allow(dead_code, reason = "not every test needs it")]
    pub fn file(&self, machine_id: &str) -> PathBuf {
        let name = format!("machines/{machine_id}.json");
        self.data_dir().join(name)
    }
}

/// For 127.0.0.1, until 2126, and signed by itself. Its key is beside it, for tests only.
pub fn certificate() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hub-certificate.pem")
}

fn serve(data: &tempfile::TempDir, listen: &str, tls: bool) -> (Process, String, HubId) {
    let mut command = command(data, &["hub", "serve", "--listen", listen]);
    if tls {
        let key = certificate().with_file_name("hub-certificate.key.pem");
        command.arg("--tls-cert").arg(certificate());
        command.arg("--tls-key").arg(key);
    }
    let log = File::options()
        .create(true)
        .append(true)
        .open(data.path().join("log"));
    command.stdout(Stdio::piped()).stderr(log.unwrap());
    let mut process = Process(command.spawn().unwrap());
    let mut line = String::new();
    let stdout = process.0.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).expect("the hub starts");
    let listen = ready["listen"].as_str().unwrap().to_owned();
    (
        process,
        listen,
        HubId::parse(ready["hub_id"].as_str().unwrap()).unwrap(),
    )
}
