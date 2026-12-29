//! What a chat in Antigravity needs of the program that starts it: a directory of its own ([`links`]), and somebody who follows it
//! ([`client`]).

mod client;
mod links;

pub use links::{Links, prepare};
