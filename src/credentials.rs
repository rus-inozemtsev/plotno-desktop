//! Refresh token in the Credential Manager of Windows.
//!
//! @see https://docs.rs/keyring/3/keyring/struct.Entry.html

use keyring::Entry;

use crate::error::Error;

/// Returns the token, or nothing if there is none.
pub fn load(service: &str, account: &str) -> Result<Option<String>, Error> {
    match Entry::new(service, account).and_then(|entry| entry.get_password()) {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(Error::other(error)),
    }
}

/// Saves the token.
pub fn store(service: &str, account: &str, token: &str) -> Result<(), Error> {
    Entry::new(service, account)
        .and_then(|entry| entry.set_password(token))
        .map_err(Error::other)
}

/// Deletes the token.
pub fn clear(service: &str, account: &str) -> Result<(), Error> {
    match Entry::new(service, account).and_then(|entry| entry.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(Error::other(error)),
    }
}
