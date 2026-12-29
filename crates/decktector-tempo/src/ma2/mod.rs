//! Tempo output for grandMA2: sets Speed Masters over the desk's telnet
//! remote (grandMA2 onPC included).
//!
//! One TCP session, lines ended by CR LF: `Login "user" "password"`, then
//! `SpecialMaster 3.N At <whole BPM>` each time a route's rounded BPM
//! changes. Telnet carries all of it, password included, in clear text.
//!
//! **To be validated on a real desk:** the login replies [`reply`] looks for
//! are an assumption, not taken from a documented protocol. That is why an
//! unknown reply does not stop the output: the BPM is sent all the same and
//! the status says [`Ma2State::LoginUnconfirmed`].

mod command;
mod config;
mod link_timeout;
mod reply;
mod service;
mod session;
#[cfg(test)]
mod tests;

pub use config::{CredentialProblem, Ma2OutputConfig, Password, SpeedMasterRoute, DEFAULT_PORT};
pub use service::{Ma2OutputService, Ma2OutputStatus, Ma2RouteStatus, Ma2State};
