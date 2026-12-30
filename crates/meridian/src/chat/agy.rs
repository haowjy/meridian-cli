//! What a chat in Antigravity needs of the program that starts it: a directory of its own ([`links`]), and somebody who follows it
//! ([`client`]).

mod client;
mod links;
mod saved;
mod way;

pub use client::{Client, hook_name};
pub use links::prepare;
pub use way::Way;
