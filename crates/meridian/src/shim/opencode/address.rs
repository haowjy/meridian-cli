//! Where a chat's TUI finds its proxy. **OpenCode keeps the tabs of a window by the address that it was given**, its path
//! included, so a chat has the same one each time that it is opened. Where that can't be, it opens all the same, without them.

use crate::transport::{Home, hash};
use hyper::Uri;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::net::{TcpListener, TcpSocket};

/// Below the ports that Linux, macOS and Windows give out by themselves.
const FIRST_PORT: u16 = 0x4000;
const PORTS: u16 = 0x4000;

/// The path in the address, which is no other chat's. Two chats can have the same port, one after the other, and would then
/// have each other's tabs.
pub struct Name(String);

impl Name {
    pub fn new(home: &Home, handle: &str) -> Self {
        Self(format!("{}-{handle}", home.id))
    }

    pub async fn listen(&self) -> io::Result<TcpListener> {
        match self.listen_as_ever() {
            Ok(listener) => Ok(listener),
            Err(error) => {
                eprintln!("this chat's own port isn't free, so its tabs don't come back: {error}");
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await
            }
        }
    }

    fn listen_as_ever(&self) -> io::Result<TcpListener> {
        let digits = &hash(&self.0)[..4];
        let digits = u16::from_str_radix(digits, 16).expect("a hash is hexadecimal");
        let port = FIRST_PORT + digits % PORTS;
        // macOS and Windows would let us take the port on this one address from a program that has it on all.
        bind(Ipv4Addr::UNSPECIFIED, port)?;
        bind(Ipv4Addr::LOCALHOST, port)?.listen(1024)
    }

    pub fn url(&self, address: SocketAddr) -> String {
        format!("http://{address}/{}", self.0)
    }

    /// What a request asks of the server, if it was meant for this chat.
    pub fn below(&self, asked: &Uri) -> Option<Uri> {
        let asked = asked.path_and_query()?.as_str().strip_prefix('/')?;
        let below = asked.strip_prefix(self.0.as_str())?;
        below.starts_with('/').then(|| below.parse().ok())?
    }
}

fn bind(address: Ipv4Addr, port: u16) -> io::Result<TcpSocket> {
    let socket = TcpSocket::new_v4()?;
    // Or connections that have just been closed would keep it. On Windows they don't, and this would mean something else.
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind((address, port).into())?;
    Ok(socket)
}
