//! Refresh token in the keychain of macOS.
//!
//! @see https://docs.rs/security-framework/latest/security_framework/passwords/index.html

use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};

use crate::error::Error;

/// Status of the keychain about a missing item.
const NOT_FOUND: i32 = -25300;

/// Returns the token, or nothing if there is none.
pub fn load(service: &str, account: &str) -> Result<Option<String>, Error> {
    match get_generic_password(service, account) {
        Ok(token) => String::from_utf8(token).map(Some).map_err(Error::other),
        Err(error) if error.code() == NOT_FOUND => Ok(None),
        Err(error) => Err(Error::other(error)),
    }
}

/// Saves the token.
pub fn store(service: &str, account: &str, token: &str) -> Result<(), Error> {
    set_generic_password(service, account, token.as_bytes()).map_err(Error::other)
}

/// Deletes the token.
pub fn clear(service: &str, account: &str) -> Result<(), Error> {
    match delete_generic_password(service, account) {
        Err(error) if error.code() != NOT_FOUND => Err(Error::other(error)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials;

    /// Name of the account of the test items.
    const ACCOUNT: &str = "plotno-desktop-test";

    /// Keychain item that is deleted at the end of a test.
    struct Item(String);

    impl Item {
        /// Chooses a unique name.
        fn new(name: &str) -> Self {
            Self(format!("by.plotno.desktop.{name}.{}", std::process::id()))
        }
    }

    impl Drop for Item {
        fn drop(&mut self) {
            let _ = clear(&self.0, ACCOUNT);
        }
    }

    #[test]
    fn keeps_replaces_and_deletes_a_token() {
        let item = Item::new("keeps");
        assert_eq!(load(&item.0, ACCOUNT), Ok(None));
        store(&item.0, ACCOUNT, "first").unwrap();
        store(&item.0, ACCOUNT, "second").unwrap();
        assert_eq!(load(&item.0, ACCOUNT), Ok(Some("second".into())));
        clear(&item.0, ACCOUNT).unwrap();
        clear(&item.0, ACCOUNT).unwrap();
        assert_eq!(load(&item.0, ACCOUNT), Ok(None));
    }

    #[test]
    fn reads_and_replaces_a_token_that_the_keyring_library_saved() {
        let item = Item::new("keyring");
        credentials::store(&item.0, ACCOUNT, "old").unwrap();
        assert_eq!(load(&item.0, ACCOUNT), Ok(Some("old".into())));
        store(&item.0, ACCOUNT, "new").unwrap();
        assert_eq!(credentials::load(&item.0, ACCOUNT), Ok(Some("new".into())));
        clear(&item.0, ACCOUNT).unwrap();
        assert_eq!(credentials::load(&item.0, ACCOUNT), Ok(None));
        credentials::clear(&item.0, ACCOUNT).unwrap();
    }
}
