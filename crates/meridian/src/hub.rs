//! What a person's machines meet at: `meridian-next hub serve`, and what a machine says to it. The hub
//! says who is reachable, and nothing it says is authority.

pub mod admin;
pub mod circuit;
pub mod dial;
pub mod frame;
pub mod keys;
pub mod log;
pub mod peer;
pub mod presence;
mod registry;
pub mod retry;
pub mod server;
pub mod socket;
pub mod stream;
