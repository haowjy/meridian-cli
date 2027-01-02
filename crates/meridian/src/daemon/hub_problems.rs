//! What is wrong between this machine and its hub, in words for its owner: the problem, and what to do about it.

use crate::hub::frame;
use crate::hub::socket::{Ended, certificate_problem};
use crate::transport::error;
use crate::wire::{HubProblem, Refusal};
use std::io;

pub fn problem(code: &str, message: String, next_step: impl Into<String>) -> HubProblem {
    HubProblem {
        code: code.to_owned(),
        message,
        next_step: next_step.into(),
    }
}

/// Of an error whose first line says what is wrong, and the next what to do.
pub fn told(code: &str, error: &io::Error) -> HubProblem {
    let text = error.to_string();
    let (message, next_step) = text.split_once('\n').unwrap_or((&text, ""));
    problem(code, message.to_owned(), next_step)
}

/// The other way round.
pub fn failed(problem: &HubProblem) -> io::Error {
    let message = format!("{}\n{}", problem.message, problem.next_step);
    io::Error::other(Refusal::new(&problem.code, message))
}

/// The one way a damaged `device.key` is reported, whoever comes across it.
pub fn key_unreadable(error: &io::Error) -> HubProblem {
    told("key_unreadable", error)
}

pub fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

pub fn not_joined() -> io::Error {
    invalid("this machine is in no hub. `meridian-next hub join <address>` joins one")
}

/// What a hub sends may be anything, and goes to a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|it| if it.is_control() { ' ' } else { it })
        .collect()
}

pub fn explain(url: &str, machine_id: &str, ended: &Ended) -> HubProblem {
    let certificate = match ended {
        Ended::Broken(problem) => certificate_problem(problem),
        _ => None,
    };
    if let Some(why) = certificate {
        return HubProblem {
            code: "bad_certificate".to_owned(),
            message: format!("the certificate of {url} isn't accepted: {}", printable(&why)),
            next_step: "If the hub has a certificate of its own, join again with --ca-cert and the certificate that \
                        signed it."
                .to_owned(),
        };
    }
    let (code, message, next_step) = match ended {
        Ended::Broken(problem) => (
            "unreachable",
            format!("{url} can't be reached: {problem}"),
            "Look whether the hub runs, this machine is online and the address is right. It is tried again by itself, at \
             least every 30 seconds.",
        ),
        Ended::WrongAddress(why) => (
            "bad_address",
            format!("{url} can't be the hub's address: {why}"),
            "Waiting won't help. Join again with the right one, which `meridian-next hub serve` and whatever is in front of \
             it decide.",
        ),
        Ended::WrongCaCert(why) => (
            "bad_ca_cert",
            format!("the certificate given with --ca-cert can't be used: {why}"),
            "Waiting won't help. Join again with the path of a certificate in PEM.",
        ),
        Ended::WrongHub => (
            "wrong_hub",
            format!("another hub answers at {url} than the one that was meant"),
            "Look whether the address and the token are of the same hub. If the hub was set up anew: `meridian-next \
             hub leave`, then join it.",
        ),
        Ended::BadFrame => (
            "bad_frame",
            format!("what {url} sent can't be read"),
            "Look whether it is a Meridian hub, and whether both are up to date.",
        ),
        // Below 4000 are WebSocket's own codes, which a proxy uses too. No hub has refused anything with those.
        Ended::Closed(closed) if closed.code < 4000 => (
            "closed",
            match closed.code {
                1001 | 1012 => {
                    format!("{url} has closed the connection, as when it stops or restarts")
                }
                code => format!("{url} has closed the connection (WebSocket code {code})"),
            },
            "It is tried again by itself.",
        ),
        Ended::Closed(closed) => {
            let refusal = frame::Refusal::ALL.into_iter().find(|it| closed.is(*it));
            let (word, sentence) = closed.parts();
            return HubProblem {
                code: refusal.map_or("closed", |_| word).to_owned(),
                message: format!("the hub refuses: {}", printable(sentence)),
                next_step: after(refusal, machine_id),
            };
        }
    };
    HubProblem {
        code: code.to_owned(),
        message: printable(&message),
        next_step: next_step.to_owned(),
    }
}

/// What to do after a hub has refused this machine.
fn after(refusal: Option<frame::Refusal>, machine_id: &str) -> String {
    use frame::Refusal::*;
    let text = match refusal {
        Some(VersionMismatch | BadFrame) => {
            "Upgrade Meridian here or on the hub's machine, whichever is older."
        }
        Some(UnknownMachine) => {
            "The hub has lost its data, or had another. Join again with a new token."
        }
        Some(Revoked | IdentityRevoked) => {
            "Join again with a new token. This machine gets a new key then, and those that trusted it have to trust that: \
             `meridian-next hub trust --replace` there, after comparing fingerprints."
        }
        Some(AlreadyEnrolled) => {
            return format!(
                "If this home is a copy of another machine's, delete its `machine.json` and join again: it is a machine of \
                 its own then. If not, this machine had another key there, which is lost or was for another --kind: run \
                 `meridian-next hub revoke {machine_id}` on the hub's computer, then join again. Those that trusted it have \
                 to trust its new key then."
            );
        }
        Some(Duplicate) => {
            return format!(
                "This home was copied, and both copies run. Two steps, in this order:\n  \
                 On the computer with the copy, run `meridian-next hub leave`. If the copy is to be in the hub too, delete its \
                 `machine.json` before it joins again: it is a machine of its own then.\n  \
                 On the hub's computer, run `meridian-next hub unquarantine {machine_id}`.\n  \
                 The one that you keep needs nothing: it connects by itself within half a minute after both."
            );
        }
        Some(TokenKind) => {
            "Make one with the right --kind, or join with the --kind that it was made for."
        }
        Some(TokenUnknown | TokenExpired | TokenUsed) => {
            "Make another on the hub's machine with `meridian-next hub token create`, and join with that."
        }
        Some(BadSignature) => "Look whether Meridian is up to date on both machines.",
        Some(TooSlow | Superseded | Busy) | None => "It is tried again by itself.",
    };
    text.to_owned()
}
