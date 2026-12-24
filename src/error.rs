//! Errors of the sign-in and of the requests to the services.
//!
//! @see https://docs.rs/ureq/latest/ureq/enum.Error.html

use std::fmt;

/// Reason why a request or a sign-in failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The user is not signed in, or the auth service has ended the sign-in.
    SignedOut,
    /// The user declined the sign-in, did not finish it in time or started another one.
    SignInCancelled,
    /// The server cannot be reached.
    Offline,
    /// Any other failure, with its description for the log.
    Failed(String),
}

impl Error {
    /// Wraps an unexpected error.
    pub fn other(error: impl fmt::Display) -> Self {
        Self::Failed(error.to_string())
    }
}

impl fmt::Display for Error {
    /// Writes the description for the log.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::SignedOut => "the user is not signed in",
            Self::SignInCancelled => "the sign-in is cancelled",
            Self::Offline => "the server cannot be reached",
            Self::Failed(details) => details,
        })
    }
}

impl std::error::Error for Error {}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Io(_)
            | ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(_) => Self::Offline,
            error => Self::other(error),
        }
    }
}
