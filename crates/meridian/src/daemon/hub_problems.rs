//! What is wrong between this machine and its hub, in words for its owner: the problem, and what to do about it.

use crate::hub::frame::Refusal;
use crate::hub::socket::{Ended, certificate_problem};
use crate::transport::error;
use crate::wire::HubProblem;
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
    io::Error::other(format!("{}\n{}", problem.message, problem.next_step))
}

/// The one way a damaged `device.key` is reported, whoever comes across it.
pub fn key_unreadable(error: &io::Error) -> HubProblem {
    told("key_unreadable", error)
}

pub fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

pub fn not_joined() -> io::Error {
    invalid(
        "this machine is in no hub. `meridian-next hub join <address> --token <token>` joins one",
    )
}

/// What a hub sends may be anything, and goes to a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|it| if it.is_control() { ' ' } else { it })
        .collect()
}

pub fn explain(url: &str, ended: &Ended) -> HubProblem {
    const REJOIN: &str = "Run `meridian-next hub leave`, then join again with a new token. This machine then has a new \
         key, so the machines that trust it need `meridian-next hub trust --replace`.";
    const TOKEN: &str = "Make another on the hub's machine with `meridian-next hub token create`, and join with that.";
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
            "Look whether the hub runs and this machine is online. It is tried again by itself, at least every 30 \
             seconds.",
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
        Ended::Closed(closed) => {
            let refusal = Refusal::ALL.into_iter().find(|it| closed.is(*it));
            let word = closed.reason.split(':').next().unwrap_or_default();
            let next_step = match refusal {
                Some(Refusal::VersionMismatch | Refusal::BadFrame) => {
                    "Upgrade Meridian here or on the hub's machine, whichever is older."
                }
                Some(Refusal::UnknownMachine) => {
                    "The hub has lost its data, or had another. Join again with a new token."
                }
                Some(Refusal::Revoked | Refusal::IdentityRevoked) => REJOIN,
                Some(Refusal::AlreadyEnrolled) => {
                    "This machine had another key before. On the hub's machine, run `meridian-next hub revoke` with this \
                     machine's name or ID, then join again."
                }
                Some(Refusal::Duplicate) => {
                    "This home was copied, and both copies run. On the copy, run `meridian-next hub leave` and delete \
                     `machine.json` from its home: it is a machine of its own then, and can join. After that, run \
                     `meridian-next hub unquarantine` on the hub's machine."
                }
                Some(Refusal::TokenKind) => {
                    "Make one with the right --kind, or set hub.kind in config.toml."
                }
                Some(Refusal::TokenUnknown | Refusal::TokenExpired | Refusal::TokenUsed) => TOKEN,
                Some(Refusal::BadSignature) => {
                    "Look whether Meridian is up to date on both machines."
                }
                Some(Refusal::TooSlow | Refusal::Superseded | Refusal::Busy) | None => {
                    "It is tried again by itself."
                }
            };
            let known = refusal.map(|_| printable(word));
            return HubProblem {
                code: known.unwrap_or_else(|| "closed".to_owned()),
                message: format!("the hub refuses: {}", printable(&ended.to_string())),
                next_step: next_step.to_owned(),
            };
        }
    };
    HubProblem {
        code: code.to_owned(),
        message: printable(&message),
        next_step: next_step.to_owned(),
    }
}
