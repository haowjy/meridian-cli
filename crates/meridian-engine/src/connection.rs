//! Starts what carries an engine's lines to its CLI and back, as [`LaunchPlan::connection`] says.
//!
//! [`LaunchPlan::connection`]: crate::contract::LaunchPlan

use crate::contract::Connection;
use crate::http;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::mpsc::{Sender, channel};
use std::thread;

impl Connection {
    /// What the CLI needs of it in its environment. `password` is a new random one.
    pub fn variable(&self, password: &str) -> Option<(OsString, OsString)> {
        match self {
            Self::Stdio => None,
            Self::Http(server) => Some((server.password_variable.into(), password.into())),
        }
    }

    /// Every line given to the sender goes to the CLI, in order and without its newline. `emit` takes each line for
    /// the engine, and nothing once the CLI's output has ended. The CLI's stdin closes only when the host has
    /// dropped both `stdin` and the sender.
    pub fn start(
        self,
        password: String,
        stdin: &File,
        stdout: impl Read + Send + 'static,
        emit: impl Fn(Option<String>) + Clone + Send + 'static,
    ) -> io::Result<Sender<String>> {
        let (sender, lines) = channel::<String>();
        match self {
            Self::Stdio => {
                let mut stdin = stdin.try_clone()?;
                // On a thread of its own: the CLI may be slow to read.
                thread::spawn(move || {
                    for line in lines {
                        // It fails when the CLI has closed its stdin; its end says the rest.
                        if stdin.write_all((line + "\n").as_bytes()).is_err() {
                            return;
                        }
                    }
                });
                thread::spawn(move || {
                    let lines = BufReader::new(stdout).split(b'\n').map_while(Result::ok);
                    for line in lines {
                        emit(Some(String::from_utf8_lossy(&line).into_owned()));
                    }
                    emit(None);
                });
            }
            Self::Http(server) => {
                thread::spawn(move || {
                    let said = emit.clone();
                    http::run(server, &password, stdout, lines, move |line| {
                        said(Some(line));
                    });
                    emit(None);
                });
            }
        }
        Ok(sender)
    }
}
