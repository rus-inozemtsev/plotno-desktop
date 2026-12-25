//! Sign-in with the plotno account through the browser.
//!
//! @see https://www.rfc-editor.org/rfc/rfc6749#section-5.2
//! @see https://www.rfc-editor.org/rfc/rfc7636
//! @see https://www.rfc-editor.org/rfc/rfc8252
//! @see https://www.rfc-editor.org/rfc/rfc8707
//! @see https://better-auth.com/docs/plugins/oauth-provider
//! @see https://openid.net/specs/openid-connect-core-1_0.html#UserInfo

use std::{
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use url::Url;

#[cfg(windows)]
use crate::credentials as storage;
#[cfg(target_os = "macos")]
use crate::keychain as storage;
use crate::{
    callback::{Callback, build_done_page},
    error::Error,
    http::CLIENT,
};

/// Permissions that the app requests.
const SCOPE: &str = "openid profile email offline_access";

/// Time before the expiration at which an access token is replaced.
const EXPIRY_MARGIN: Duration = Duration::from_secs(120);

/// Error code of the auth service about a grant that is not valid any more.
const REJECTED_GRANT: &str = "invalid_grant";

/// Largest accepted size of an avatar in bytes.
const MAX_AVATAR_SIZE: u64 = 512 * 1024;

/// Settings of the sign-in in an app.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Name of the app on the page that the browser shows after the sign-in.
    pub app: &'static str,
    /// Whether this page is dark.
    pub is_dark: bool,
    /// Address of the auth API.
    pub auth_url: &'static str,
    /// Identifier of the app in the auth service. It is also the account of the keychain item.
    pub client_id: &'static str,
    /// Address of the service for which access tokens are issued.
    pub resource: &'static str,
    /// Name of the keychain item with the refresh token.
    pub keychain_service: &'static str,
}

/// Access token with the time of its replacement.
struct AccessToken {
    value: String,
    replace_at: SystemTime,
}

/// Tokens of the signed-in user in the memory of the app.
struct Session {
    access: Option<AccessToken>,
    unsaved: Option<UnsavedToken>,
}

/// Refresh token that the system storage has not accepted yet.
struct UnsavedToken {
    value: String,
    /// Stored token that it replaces. Another stored token comes from another process.
    replaces: String,
}

/// Functions of the system storage. They take the names of the service and of the account.
struct Storage {
    load: fn(&str, &str) -> Result<Option<String>, Error>,
    store: fn(&str, &str, &str) -> Result<(), Error>,
    clear: fn(&str, &str) -> Result<(), Error>,
}

/// Part of an access token with the identifier of the user.
#[derive(Deserialize)]
struct Claims {
    sub: String,
}

/// Answer of the token address.
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

/// Error answer of the token address.
#[derive(Deserialize)]
struct Rejection {
    error: String,
}

/// Account of the user on this computer.
pub struct Account {
    options: Options,
    storage: Storage,
    /// Current tokens. The lock also prevents parallel changes of the refresh token.
    session: Mutex<Session>,
    /// Number of the latest sign-in attempt.
    attempt: AtomicUsize,
}

impl Account {
    /// Creates the account of an app.
    pub const fn new(options: Options) -> Self {
        Self {
            options,
            storage: Storage {
                load: storage::load,
                store: storage::store,
                clear: storage::clear,
            },
            session: Mutex::new(Session {
                access: None,
                unsaved: None,
            }),
            attempt: AtomicUsize::new(0),
        }
    }

    /// Tells whether this computer has a refresh token. Does not wait for a running request.
    pub fn is_signed_in(&self) -> Result<bool, Error> {
        self.load_stored_token().map(|token| token.is_some())
    }

    /// Returns a valid access token.
    ///
    /// - returns the current token until the time of its replacement
    /// - otherwise exchanges the refresh token for new tokens
    /// - repeats the exchange if another process has replaced the rejected refresh token
    /// - deletes the refresh token and returns the signed-out error if the auth service rejects it
    /// - keeps the refresh token after any other failure
    pub fn access_token(&self) -> Result<String, Error> {
        let mut session = self.lock_session();
        self.save_refresh_token(&mut session);
        if let Some(token) = &session.access
            && SystemTime::now() < token.replace_at
        {
            return Ok(token.value.clone());
        }
        let (mut sent, mut replaces) = match &session.unsaved {
            Some(token) => (token.value.clone(), token.replaces.clone()),
            None => {
                let stored = self.load_stored_token()?.ok_or(Error::SignedOut)?;
                (stored.clone(), stored)
            }
        };
        let mut result = self.refresh(&sent);
        if is_signed_out(&result)
            && let Some(stored) = self
                .load_stored_token()?
                .filter(|stored| *stored != sent && *stored != replaces)
        {
            session.unsaved = None;
            (sent, replaces) = (stored.clone(), stored);
            result = self.refresh(&sent);
        }
        if is_signed_out(&result) {
            self.forget(&mut session)?;
        }
        let tokens = result?;
        session.unsaved = Some(UnsavedToken {
            value: tokens.refresh_token.clone(),
            replaces,
        });
        if !self.save_refresh_token(&mut session) {
            return Err(Error::other("another process has changed the sign-in"));
        }
        Ok(set_access_token(&mut session, tokens))
    }

    /// Marks an access token that a service has rejected as expired. Keeps a newer one.
    pub fn expire_access_token(&self, rejected: &str) {
        let mut session = self.lock_session();
        if session
            .access
            .as_ref()
            .is_some_and(|token| token.value == rejected)
        {
            session.access = None;
        }
    }

    /// Returns the identifier of the user from the access token.
    pub fn user_id(&self) -> Result<String, Error> {
        parse_user_id(&self.access_token()?)
    }

    /// Requests the description of the user, such as the name and the email.
    pub fn request_profile<T: DeserializeOwned>(&self) -> Result<T, Error> {
        self.request_profile_with(&self.access_token()?)
    }

    /// Requests the description of the user with an access token that the app already has.
    pub fn request_profile_with<T: DeserializeOwned>(&self, token: &str) -> Result<T, Error> {
        let mut answer = CLIENT
            .get(format!("{}/oauth2/userinfo", self.options.auth_url))
            .header("authorization", format!("Bearer {token}"))
            .call()?;
        match answer.status().as_u16() {
            200 => Ok(answer.body_mut().read_json()?),
            status => Err(Error::Failed(format!("profile status {status}"))),
        }
    }

    /// Downloads the avatar of a user from the address in the description of the user.
    ///
    /// - accepts only an address of an avatar on the auth service
    /// - does not follow redirects and does not send the access token
    /// - returns a WebP picture of a limited size, or nothing if the avatar was replaced or removed
    pub fn request_avatar(&self, address: &str) -> Result<Option<Vec<u8>>, Error> {
        let folder =
            Url::parse(&format!("{}/avatar/", self.options.auth_url)).map_err(Error::other)?;
        let address = Url::parse(address).map_err(Error::other)?;
        if address.origin() != folder.origin() || !address.path().starts_with(folder.path()) {
            return Err(Error::Failed("avatar address of another service".into()));
        }
        let mut answer = CLIENT.get(address.as_str()).call()?;
        match answer.status().as_u16() {
            200 => Ok(Some(
                answer
                    .body_mut()
                    .with_config()
                    .limit(MAX_AVATAR_SIZE)
                    .read_to_vec()?,
            )),
            404 => Ok(None),
            status => Err(Error::Failed(format!("avatar status {status}"))),
        }
    }

    /// Signs the user in through the browser. Blocks the thread until the end of the sign-in.
    ///
    /// - replaces the previous attempt
    /// - opens the authorization page with the given function
    /// - waits for the browser to return with a code
    /// - exchanges the code for tokens and saves them
    /// - revokes the new tokens if they are not saved or the attempt was replaced during the exchange
    /// - keeps the previous sign-in after a failure
    pub fn sign_in<E: From<Error>>(
        &self,
        language: &str,
        open: impl FnOnce(&str) -> Result<(), E>,
    ) -> Result<(), E> {
        let attempt = self.attempt.fetch_add(1, Ordering::SeqCst) + 1;
        let is_current = || self.attempt.load(Ordering::SeqCst) == attempt;
        let page = build_done_page(self.options.app, language, self.options.is_dark);
        let callback = Callback::listen(page)?;
        let state = random_text()?;
        let verifier = random_text()?;
        open(
            self.authorize_url(&callback.redirect_uri, &state, &verifier)?
                .as_str(),
        )?;
        let code = callback.wait(&state, is_current)?;
        let tokens = self
            .request_tokens(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &callback.redirect_uri),
                ("code_verifier", &verifier),
            ])
            .map_err(|error| match error {
                Error::SignedOut => Error::other("the auth service rejected the code"),
                error => error,
            })?;
        let mut session = self.lock_session();
        let result = if is_current() {
            self.store_token(&tokens.refresh_token)
        } else {
            Err(Error::SignInCancelled)
        };
        if let Err(error) = result {
            drop(session);
            self.revoke(&tokens.refresh_token);
            return Err(error.into());
        }
        session.unsaved = None;
        set_access_token(&mut session, tokens);
        Ok(())
    }

    /// Signs the user out.
    ///
    /// - cancels the sign-in that is in progress
    /// - deletes the tokens from this computer
    /// - revokes the refresh token in the auth service, and logs a failure of this step
    pub fn sign_out(&self) -> Result<(), Error> {
        self.attempt.fetch_add(1, Ordering::SeqCst);
        let refresh_token = {
            let mut session = self.lock_session();
            let refresh_token = self.load_refresh_token(&session)?;
            self.forget(&mut session)?;
            refresh_token
        };
        if let Some(token) = refresh_token {
            self.revoke(&token);
        }
        Ok(())
    }

    /// Locks the current tokens.
    fn lock_session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the current refresh token.
    fn load_refresh_token(&self, session: &Session) -> Result<Option<String>, Error> {
        match &session.unsaved {
            Some(token) => Ok(Some(token.value.clone())),
            None => self.load_stored_token(),
        }
    }

    /// Reads the refresh token from the system storage.
    fn load_stored_token(&self) -> Result<Option<String>, Error> {
        (self.storage.load)(self.options.keychain_service, self.options.client_id)
    }

    /// Writes a refresh token to the system storage.
    fn store_token(&self, token: &str) -> Result<(), Error> {
        (self.storage.store)(self.options.keychain_service, self.options.client_id, token)
    }

    /// Moves the unsaved refresh token to the system storage.
    ///
    /// - keeps the token in memory and logs the failure if the storage does not accept it
    /// - forgets the tokens in memory and returns false if another process has changed the stored one
    fn save_refresh_token(&self, session: &mut Session) -> bool {
        let Some(token) = &session.unsaved else {
            return true;
        };
        let result = self.load_stored_token().and_then(|stored| {
            let is_same = stored.as_ref() == Some(&token.replaces);
            if is_same {
                self.store_token(&token.value)?;
            }
            Ok(is_same)
        });
        match result {
            Ok(is_same) => {
                session.unsaved = None;
                if !is_same {
                    session.access = None;
                }
                is_same
            }
            Err(error) => {
                eprintln!("Failed to save the refresh token: {error}");
                true
            }
        }
    }

    /// Deletes the tokens from this computer.
    fn forget(&self, session: &mut Session) -> Result<(), Error> {
        session.access = None;
        (self.storage.clear)(self.options.keychain_service, self.options.client_id)?;
        session.unsaved = None;
        Ok(())
    }

    /// Exchanges a refresh token for new tokens.
    fn refresh(&self, refresh_token: &str) -> Result<Tokens, Error> {
        self.request_tokens(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
    }

    /// Returns the address of the authorization page.
    fn authorize_url(&self, redirect_uri: &str, state: &str, verifier: &str) -> Result<Url, Error> {
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
        Url::parse_with_params(
            &format!("{}/oauth2/authorize", self.options.auth_url),
            [
                ("response_type", "code"),
                ("client_id", self.options.client_id),
                ("redirect_uri", redirect_uri),
                ("scope", SCOPE),
                ("resource", self.options.resource),
                ("state", state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )
        .map_err(Error::other)
    }

    /// Requests tokens.
    ///
    /// - sends a form to the token address
    /// - returns the signed-out error if the auth service answers that the grant is not valid
    /// - returns the tokens
    fn request_tokens(&self, form: &[(&str, &str)]) -> Result<Tokens, Error> {
        let common = [
            ("client_id", self.options.client_id),
            ("resource", self.options.resource),
        ];
        let mut answer = CLIENT
            .post(format!("{}/oauth2/token", self.options.auth_url))
            .send_form(form.iter().copied().chain(common))?;
        let status = answer.status();
        if status == 200 {
            return Ok(answer.body_mut().read_json()?);
        }
        let code = answer
            .body_mut()
            .read_json::<Rejection>()
            .map(|rejection| rejection.error)
            .unwrap_or_default();
        if status.is_client_error() && code == REJECTED_GRANT {
            return Err(Error::SignedOut);
        }
        Err(Error::Failed(format!(
            "token status {} {code}",
            status.as_u16()
        )))
    }

    /// Revokes a refresh token in the auth service and logs a failure.
    fn revoke(&self, refresh_token: &str) {
        let result = CLIENT
            .post(format!("{}/oauth2/revoke", self.options.auth_url))
            .send_form([
                ("client_id", self.options.client_id),
                ("token", refresh_token),
                ("token_type_hint", "refresh_token"),
            ]);
        match result {
            Ok(answer) if !answer.status().is_success() => {
                eprintln!("Failed to revoke the token: status {}", answer.status());
            }
            Ok(_) => {}
            Err(error) => eprintln!("Failed to revoke the token: {error}"),
        }
    }
}

/// Tells whether the auth service has rejected the grant.
fn is_signed_out(result: &Result<Tokens, Error>) -> bool {
    matches!(result, Err(Error::SignedOut))
}

/// Makes a new access token the current one and returns it.
fn set_access_token(session: &mut Session, tokens: Tokens) -> String {
    let lifetime = Duration::from_secs(tokens.expires_in).saturating_sub(EXPIRY_MARGIN);
    session.access = Some(AccessToken {
        value: tokens.access_token.clone(),
        replace_at: SystemTime::now() + lifetime,
    });
    tokens.access_token
}

/// Generates a random text that is safe in addresses.
fn random_text() -> Result<String, Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(Error::other)?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(bytes))
}

/// Reads the identifier of the user from an access token without a check of its signature.
pub fn parse_user_id(token: &str) -> Result<String, Error> {
    let payload = token.split('.').nth(1).unwrap_or_default();
    let json = BASE64_URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(Error::other)?;
    let claims: Claims = serde_json::from_slice(&json).map_err(Error::other)?;
    Ok(claims.sub)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::{
        cell::Cell,
        collections::HashMap,
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, mpsc::channel},
        thread,
    };

    use super::*;

    thread_local! {
        /// Whether the storage of the test rejects new tokens.
        static IS_READ_ONLY: Cell<bool> = const { Cell::new(false) };
    }

    /// Saves a token unless the storage is read-only.
    fn store(service: &str, account: &str, token: &str) -> Result<(), Error> {
        if IS_READ_ONLY.get() {
            return Err(Error::other("read-only"));
        }
        storage::store(service, account, token)
    }

    /// Request that the auth server of a test received.
    #[derive(Clone, Debug)]
    struct Received {
        path: String,
        form: HashMap<String, String>,
    }

    /// Auth server with prepared answers of the token address.
    struct Server {
        account: Account,
        answers: Arc<Mutex<Vec<(u16, String)>>>,
        received: Arc<Mutex<Vec<Received>>>,
        /// Function that runs once before the next answer of the token address.
        hook: Arc<Mutex<Option<Hook>>>,
    }

    /// Function that a test runs on the thread of the server.
    type Hook = Box<dyn FnOnce() + Send>;

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = storage::clear(
                self.account.options.keychain_service,
                self.account.options.client_id,
            );
        }
    }

    impl Server {
        /// Starts the server and creates an account that uses it.
        fn start(name: &str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let service = format!("by.plotno.desktop.{name}.{}", std::process::id());
            let answers: Arc<Mutex<Vec<(u16, String)>>> = Arc::default();
            let received: Arc<Mutex<Vec<Received>>> = Arc::default();
            let hook: Arc<Mutex<Option<Hook>>> = Arc::default();
            let mut server = Self {
                account: Account::new(Options {
                    app: "Test",
                    is_dark: false,
                    auth_url: address.leak(),
                    client_id: "test-desktop",
                    resource: "https://test.plotno.by",
                    keychain_service: service.leak(),
                }),
                answers: Arc::clone(&answers),
                received: Arc::clone(&received),
                hook: Arc::clone(&hook),
            };
            server.account.storage.store = store;
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                    let mut length = 0;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let form = url::form_urlencoded::parse(&body).into_owned().collect();
                    let (status, answer) = match path.as_str() {
                        "/oauth2/token" => {
                            let action = hook.lock().unwrap().take();
                            if let Some(action) = action {
                                action();
                            }
                            answers.lock().unwrap().remove(0)
                        }
                        "/oauth2/userinfo" => (200, r#"{"name":"A","email":"a@b.c"}"#.into()),
                        "/avatar/small" => (200, "picture".into()),
                        "/avatar/large" => (200, "x".repeat(MAX_AVATAR_SIZE as usize + 1)),
                        "/avatar/moved" => (302, String::new()),
                        "/avatar/replaced" => (404, String::new()),
                        _ => (200, "{}".into()),
                    };
                    received.lock().unwrap().push(Received { path, form });
                    write!(
                        stream,
                        "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nLocation: /avatar/small\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    )
                    .unwrap();
                }
            });
            server
        }

        /// Prepares the next answer of the token address.
        fn answer(&self, status: u16, body: &str) {
            self.answers.lock().unwrap().push((status, body.into()));
        }

        /// Runs a function before the next answer of the token address.
        fn run_before_answer(&self, action: impl FnOnce() + Send + 'static) {
            *self.hook.lock().unwrap() = Some(Box::new(action));
        }

        /// Prepares an answer with tokens.
        fn answer_tokens(&self, name: &str, expires_in: u64) {
            let payload = BASE64_URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"user-{name}"}}"#));
            self.answer(
                200,
                &format!(
                    r#"{{"access_token":"h.{payload}.s","refresh_token":"refresh-{name}","expires_in":{expires_in}}}"#
                ),
            );
        }

        /// Returns the requests to an address.
        fn requests(&self, path: &str) -> Vec<Received> {
            let received = self.received.lock().unwrap();
            received
                .iter()
                .filter(|request| request.path == path)
                .cloned()
                .collect()
        }

        /// Signs in with a browser that returns at once, and returns the authorization address.
        fn sign_in(&self) -> Result<Url, Error> {
            let mut opened = None;
            let mut browser = None;
            let result = self.account.sign_in("en", |page| {
                let page = Url::parse(page).unwrap();
                opened = Some(page.clone());
                browser = Some(thread::spawn(move || {
                    let query: HashMap<_, _> = page.query_pairs().into_owned().collect();
                    let target = Url::parse_with_params(
                        &query["redirect_uri"],
                        [("code", "code"), ("state", &query["state"])],
                    )
                    .unwrap();
                    let mut answer = ureq::get(target.as_str()).call().unwrap();
                    assert!(
                        answer
                            .body_mut()
                            .read_to_string()
                            .unwrap()
                            .contains("return to Test.")
                    );
                }));
                Ok::<_, Error>(())
            });
            browser.unwrap().join().unwrap();
            result.map(|()| opened.unwrap())
        }
    }

    #[test]
    fn downloads_an_avatar_only_from_the_auth_service() {
        let server = Server::start("avatar");
        let auth_url = server.account.options.auth_url;
        let request = |path: &str| {
            let address = format!("{auth_url}{path}");
            server.account.request_avatar(&address)
        };
        assert_eq!(request("/avatar/small").unwrap().unwrap(), b"picture");
        assert_eq!(request("/avatar/replaced").unwrap(), None);
        for path in ["/avatar/large", "/avatar/moved"] {
            assert!(matches!(request(path), Err(Error::Failed(_))), "{path}");
        }
        assert_eq!(server.requests("/avatar/small").len(), 1);

        assert!(request("/oauth2/userinfo").is_err());
        assert!(request("/avatar/../oauth2/userinfo").is_err());
        assert!(server.requests("/oauth2/userinfo").is_empty());
        for address in [
            "https://example.com/avatar/small",
            "file:///avatar/small",
            "",
        ] {
            assert!(server.account.request_avatar(address).is_err(), "{address}");
        }
    }

    #[test]
    fn signs_in_reads_the_user_and_signs_out() {
        let server = Server::start("signs-in");
        let account = &server.account;
        assert_eq!(account.is_signed_in(), Ok(false));
        assert_eq!(account.access_token(), Err(Error::SignedOut));

        server.answer_tokens("1", 3600);
        let page = server.sign_in().unwrap();
        let query: HashMap<_, _> = page.query_pairs().into_owned().collect();
        let form = &server.requests("/oauth2/token")[0].form;
        assert_eq!(form["code"], "code");
        assert_eq!(form["redirect_uri"], query["redirect_uri"]);
        assert_eq!(form["resource"], "https://test.plotno.by");
        assert_eq!(
            BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"])),
            query["code_challenge"]
        );

        assert_eq!(account.user_id(), Ok("user-1".into()));
        let profile: HashMap<String, String> = account.request_profile().unwrap();
        let token = account.access_token().unwrap();
        assert_eq!(parse_user_id(&token), Ok("user-1".into()));
        assert_eq!(account.request_profile_with(&token), Ok(profile.clone()));
        assert_eq!(profile["email"], "a@b.c");
        assert_eq!(server.requests("/oauth2/token").len(), 1);

        account.sign_out().unwrap();
        assert_eq!(account.is_signed_in(), Ok(false));
        assert_eq!(
            server.requests("/oauth2/revoke")[0].form["token"],
            "refresh-1"
        );
    }

    #[test]
    fn continues_the_sign_in_of_an_earlier_version() {
        let server = Server::start("continues");
        let Options {
            keychain_service,
            client_id,
            ..
        } = server.account.options;
        storage::store(keychain_service, client_id, "earlier").unwrap();
        assert_eq!(server.account.is_signed_in(), Ok(true));

        server.answer_tokens("2", 3600);
        assert_eq!(server.account.user_id(), Ok("user-2".into()));
        assert_eq!(
            server.requests("/oauth2/token")[0].form["refresh_token"],
            "earlier"
        );
        assert_eq!(
            storage::load(keychain_service, client_id),
            Ok(Some("refresh-2".into()))
        );
    }

    #[test]
    fn replaces_an_expired_access_token_with_the_latest_refresh_token() {
        let server = Server::start("replaces");
        server.answer_tokens("1", EXPIRY_MARGIN.as_secs());
        server.sign_in().unwrap();
        server.answer_tokens("2", 3600);
        assert_eq!(server.account.user_id(), Ok("user-2".into()));
        server.answer_tokens("3", 3600);
        let token = server.account.access_token().unwrap();
        server.account.expire_access_token("another token");
        assert_eq!(server.account.access_token(), Ok(token.clone()));
        server.account.expire_access_token(&token);
        assert_eq!(server.account.user_id(), Ok("user-3".into()));
        let requests = server.requests("/oauth2/token");
        assert_eq!(requests[1].form["refresh_token"], "refresh-1");
        assert_eq!(requests[2].form["refresh_token"], "refresh-2");
    }

    #[test]
    fn signs_out_only_after_the_rejection_of_the_grant() {
        let server = Server::start("rejection");
        let account = &server.account;
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        for (status, body) in [
            (401, r#"{"error":"invalid_client"}"#),
            (400, r#"{"error":"invalid_target"}"#),
            (400, "<html></html>"),
            (429, "{}"),
            (502, ""),
            (500, r#"{"error":"invalid_grant"}"#),
        ] {
            server.answer(status, body);
            assert!(matches!(account.access_token(), Err(Error::Failed(_))));
            assert_eq!(account.is_signed_in(), Ok(true));
        }
        server.answer(400, r#"{"error":"invalid_grant"}"#);
        assert_eq!(account.access_token(), Err(Error::SignedOut));
        assert_eq!(account.is_signed_in(), Ok(false));
    }

    #[test]
    fn uses_the_refresh_token_of_another_process() {
        let server = Server::start("process");
        let Options {
            keychain_service,
            client_id,
            ..
        } = server.account.options;
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        server.answer(400, r#"{"error":"invalid_grant"}"#);
        server.run_before_answer(move || {
            storage::store(keychain_service, client_id, "other").unwrap();
        });
        server.answer_tokens("2", 3600);
        assert_eq!(server.account.user_id(), Ok("user-2".into()));
        assert_eq!(
            server.requests("/oauth2/token")[2].form["refresh_token"],
            "other"
        );
    }

    #[test]
    fn keeps_a_refresh_token_that_the_storage_rejects() {
        let server = Server::start("read-only");
        let account = &server.account;
        let load = || storage::load(account.options.keychain_service, "test-desktop");
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        IS_READ_ONLY.set(true);
        server.answer_tokens("2", 0);
        assert_eq!(account.user_id(), Ok("user-2".into()));
        assert_eq!(load(), Ok(Some("refresh-1".into())));
        server.answer_tokens("3", 3600);
        assert_eq!(account.user_id(), Ok("user-3".into()));
        assert_eq!(
            server.requests("/oauth2/token")[2].form["refresh_token"],
            "refresh-2"
        );
        IS_READ_ONLY.set(false);
        assert_eq!(account.user_id(), Ok("user-3".into()));
        assert_eq!(load(), Ok(Some("refresh-3".into())));
    }

    #[test]
    fn prefers_the_sign_in_of_another_process_to_an_unsaved_token() {
        let server = Server::start("prefers");
        let account = &server.account;
        let service = account.options.keychain_service;
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        IS_READ_ONLY.set(true);
        server.answer_tokens("2", 3600);
        assert_eq!(account.user_id(), Ok("user-2".into()));
        IS_READ_ONLY.set(false);
        storage::store(service, "test-desktop", "other").unwrap();
        server.answer_tokens("3", 3600);
        assert_eq!(account.user_id(), Ok("user-3".into()));
        assert_eq!(
            server.requests("/oauth2/token")[2].form["refresh_token"],
            "other"
        );
    }

    #[test]
    fn does_not_send_a_replaced_token_again() {
        let server = Server::start("again");
        let account = &server.account;
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        IS_READ_ONLY.set(true);
        server.answer_tokens("2", 0);
        account.access_token().unwrap();
        server.answer(400, r#"{"error":"invalid_grant"}"#);
        assert_eq!(account.access_token(), Err(Error::SignedOut));
        IS_READ_ONLY.set(false);
        let requests = server.requests("/oauth2/token");
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].form["refresh_token"], "refresh-2");
        assert_eq!(account.is_signed_in(), Ok(false));
    }

    #[test]
    fn keeps_the_sign_out_of_another_process_during_a_refresh() {
        let server = Server::start("sign-out");
        let service = server.account.options.keychain_service;
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        server.answer_tokens("2", 3600);
        server.run_before_answer(move || {
            storage::clear(service, "test-desktop").unwrap();
        });
        assert!(matches!(
            server.account.access_token(),
            Err(Error::Failed(_))
        ));
        assert_eq!(server.account.access_token(), Err(Error::SignedOut));
    }

    #[test]
    fn answers_about_the_sign_in_during_a_request() {
        let server = Server::start("during");
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        let (started, wait) = channel();
        let (resume, paused) = channel::<()>();
        server.run_before_answer(move || {
            started.send(()).unwrap();
            paused.recv().unwrap();
        });
        server.answer_tokens("2", 3600);
        let account = &server.account;
        thread::scope(|scope| {
            scope.spawn(|| account.access_token().unwrap());
            wait.recv().unwrap();
            assert_eq!(account.is_signed_in(), Ok(true));
            resume.send(()).unwrap();
        });
    }

    #[test]
    fn keeps_the_previous_sign_in_after_a_failed_one() {
        let server = Server::start("previous");
        server.answer_tokens("1", 3600);
        server.sign_in().unwrap();
        server.answer(400, r#"{"error":"invalid_grant"}"#);
        assert!(matches!(server.sign_in(), Err(Error::Failed(_))));
        IS_READ_ONLY.set(true);
        server.answer_tokens("2", 3600);
        assert!(matches!(server.sign_in(), Err(Error::Failed(_))));
        IS_READ_ONLY.set(false);
        assert_eq!(server.account.user_id(), Ok("user-1".into()));
        assert_eq!(
            server.requests("/oauth2/revoke")[0].form["token"],
            "refresh-2"
        );
    }

    #[test]
    fn revokes_the_tokens_of_a_replaced_attempt() {
        let server = Server::start("replaced");
        server.answer_tokens("1", 3600);
        let (started, wait) = channel();
        let (resume, paused) = channel();
        server.run_before_answer(move || {
            started.send(()).unwrap();
            paused.recv().unwrap();
        });
        let account = &server.account;
        thread::scope(|scope| {
            scope.spawn(move || {
                wait.recv().unwrap();
                account.sign_out().unwrap();
                resume.send(()).unwrap();
            });
            assert_eq!(server.sign_in(), Err(Error::SignInCancelled));
        });
        assert_eq!(server.account.is_signed_in(), Ok(false));
        assert_eq!(
            server.requests("/oauth2/revoke")[0].form["token"],
            "refresh-1"
        );
    }

    #[test]
    fn refreshes_once_for_parallel_requests() {
        let server = Server::start("parallel");
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        server.answer_tokens("2", 3600);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| assert_eq!(server.account.user_id(), Ok("user-2".into())));
            }
        });
        assert_eq!(server.requests("/oauth2/token").len(), 2);
    }

    #[test]
    fn stays_signed_in_without_a_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let mut server = Server::start("offline");
        server.answer_tokens("1", 0);
        server.sign_in().unwrap();
        server.account.options.auth_url = address.leak();
        assert_eq!(server.account.access_token(), Err(Error::Offline));
        assert_eq!(server.account.is_signed_in(), Ok(true));
        server.account.sign_out().unwrap();
        assert_eq!(server.account.is_signed_in(), Ok(false));
    }

    #[test]
    fn cancels_the_sign_in_that_a_sign_out_replaces() {
        let server = Server::start("cancels");
        let result = server.account.sign_in("en", |_| server.account.sign_out());
        assert_eq!(result, Err(Error::SignInCancelled));
        assert!(server.requests("/oauth2/token").is_empty());
    }
}
