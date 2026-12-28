//! Between the engine and a CLI that is a server, to lose its stream of events and nothing else.

use std::io::{BufRead, BufReader, Cursor, Read, Write, copy};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::spawn;

#[derive(Clone, Default)]
pub struct StreamCutter(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    cut: bool,
    streams: Vec<TcpStream>,
}

impl StreamCutter {
    /// What the CLI prints, with this cutter's address in place of its own.
    pub fn new(stdout: impl Read, events: &'static str) -> (impl Read, Self) {
        let cutter = Self::default();
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let address = line
            .split("http://")
            .nth(1)
            .and_then(|it| it.split('"').next());
        if let Some(server) = address.map(str::to_owned) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            line = line.replace(&server, &listener.local_addr().unwrap().to_string());
            let cutter = cutter.clone();
            spawn(move || {
                for client in listener.incoming().map_while(Result::ok) {
                    let (cutter, server) = (cutter.clone(), server.clone());
                    spawn(move || cutter.pass_on(client, &server, events));
                }
            });
        }
        (Cursor::new(line).chain(stdout), cutter)
    }

    fn pass_on(&self, client: TcpStream, server: &str, events: &str) -> Option<()> {
        let mut request = BufReader::new(client.try_clone().ok()?);
        let mut first = String::new();
        request.read_line(&mut first).ok()?;
        let mut server = TcpStream::connect(server).ok()?;
        if first.contains(events) {
            let mut state = self.0.lock().unwrap();
            if state.cut {
                return None;
            }
            state.streams.push(client.try_clone().ok()?);
        }
        let mut answer = server.try_clone().ok()?;
        let mut client = client;
        spawn(move || {
            let _ = copy(&mut answer, &mut client);
            let _ = client.shutdown(Shutdown::Both);
        });
        server.write_all(first.as_bytes()).ok()?;
        let _ = copy(&mut request, &mut server);
        let _ = server.shutdown(Shutdown::Both);
        Some(())
    }

    pub fn cut(&self) {
        let mut state = self.0.lock().unwrap();
        state.cut = true;
        for stream in state.streams.drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn mend(&self) {
        self.0.lock().unwrap().cut = false;
    }
}
