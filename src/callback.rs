//! Local address to which the browser returns after the sign-in.
//!
//! @see https://www.rfc-editor.org/rfc/rfc8252#section-7.3
//! @see https://doc.rust-lang.org/std/net/struct.TcpListener.html

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    thread::sleep,
    time::{Duration, Instant},
};

use url::Url;

use crate::error::Error;

/// Path to which the browser returns after the sign-in.
const PATH: &str = "/callback";

/// Time that the user has to sign in.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Interval between checks for a new connection.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Longest wait for the data of a connection.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Largest accepted size of the request line, in bytes.
const MAX_REQUEST_LINE: u64 = 16 * 1024;

/// Template of the page that the browser shows after the sign-in.
const DONE_PAGE: &str = include_str!("../pages/done.html");

/// Background and text colors of the light page, `orange-50` and `neutral-950` of Tailwind.
const LIGHT_COLORS: (&str, &str) = ("#fff7ed", "#0a0a0a");

/// Background and text colors of the dark page, `stone-950` and `orange-50` of Tailwind.
const DARK_COLORS: (&str, &str) = ("#0c0a09", "#fff7ed");

/// Builds the page that the browser shows after the sign-in.
///
/// - selects the text by the language, with English for an unknown one
/// - fills in the name of the app and the colors
pub fn build_done_page(app: &str, language: &str, is_dark: bool) -> String {
    let (language, text) = match language {
        "be" => ("be", "Гэтую ўкладку можна закрыць і вярнуцца ў {app}."),
        "ru" => ("ru", "Эту вкладку можно закрыть и вернуться в {app}."),
        _ => ("en", "You can close this tab and return to {app}."),
    };
    let (background, color) = if is_dark { DARK_COLORS } else { LIGHT_COLORS };
    DONE_PAGE
        .replace("{language}", language)
        .replace("{text}", text)
        .replace("{background}", background)
        .replace("{color}", color)
        .replace("{app}", app)
}

/// Local address to which the browser returns after the sign-in.
pub struct Callback {
    listener: TcpListener,
    /// Page that the browser shows after the sign-in.
    page: String,
    /// Address for the authorization request.
    pub redirect_uri: String,
}

impl Callback {
    /// Starts to listen on a free port of the loopback interface.
    pub fn listen(page: String) -> Result<Self, Error> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(Error::other)?;
        listener.set_nonblocking(true).map_err(Error::other)?;
        let port = listener.local_addr().map_err(Error::other)?.port();
        Ok(Self {
            listener,
            page,
            redirect_uri: format!("http://{}:{port}{PATH}", Ipv4Addr::LOCALHOST),
        })
    }

    /// Waits for the browser to return with the authorization code.
    ///
    /// - skips requests to other addresses and answers with another state
    /// - returns the code
    /// - returns an error if the user declined, the time is over or the sign-in was replaced
    pub fn wait(&self, state: &str, is_current: impl Fn() -> bool) -> Result<String, Error> {
        let start = Instant::now();
        while start.elapsed() < SIGN_IN_TIMEOUT && is_current() {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(result) = self.handle(stream, state) {
                        return result;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => sleep(POLL_INTERVAL),
                Err(error) => return Err(Error::other(error)),
            }
        }
        Err(Error::SignInCancelled)
    }

    /// Answers a connection of the browser and returns the result of the sign-in, if it has one.
    fn handle(&self, mut stream: TcpStream, state: &str) -> Option<Result<String, Error>> {
        let result = read_target(&stream).and_then(|target| parse_result(&target, state));
        let (status, page) = match result {
            Some(_) => ("200 OK", self.page.as_str()),
            None => ("404 Not Found", ""),
        };
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        if let Err(error) = stream.write_all(answer.as_bytes()) {
            eprintln!("Failed to answer the browser: {error}");
        }
        result
    }
}

/// Reads the address from the first line of an HTTP request.
fn read_target(stream: &TcpStream) -> Option<Url> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST_LINE))
        .read_line(&mut line)
        .ok()?;
    let target = line.strip_prefix("GET ")?.split(' ').next()?;
    Url::parse("http://localhost").ok()?.join(target).ok()
}

/// Extracts the result of the sign-in from the address of a request.
fn parse_result(target: &Url, state: &str) -> Option<Result<String, Error>> {
    let find = |name: &str| {
        target
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if target.path() != PATH || find("state").as_deref() != Some(state) {
        return None;
    }
    Some(find("code").ok_or(Error::SignInCancelled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_expected_state() {
        let parse = |query: &str| {
            parse_result(
                &Url::parse(&format!("http://localhost{query}")).unwrap(),
                "s",
            )
        };
        assert_eq!(parse("/callback?code=c&state=other"), None);
        assert_eq!(parse("/callback?code=c"), None);
        assert_eq!(parse("/other?code=c&state=s"), None);
        assert_eq!(parse("/callback?code=c&state=s"), Some(Ok("c".into())));
        assert_eq!(
            parse("/callback?error=access_denied&state=s"),
            Some(Err(Error::SignInCancelled))
        );
    }

    #[test]
    fn fills_in_the_page_in_each_language() {
        for (language, expected) in [("be", "be"), ("ru", "ru"), ("en", "en"), ("de", "en")] {
            for is_dark in [false, true] {
                let page = build_done_page("Kolas", language, is_dark);
                assert!(page.contains(&format!("lang=\"{expected}\"")));
                assert!(page.contains(" Kolas.</p>"));
                for name in ["language", "text", "background", "color", "app"] {
                    assert!(!page.contains(&format!("{{{name}}}")));
                }
            }
        }
    }

    #[test]
    fn stops_when_the_sign_in_is_replaced() {
        let callback = Callback::listen(String::new()).unwrap();
        assert_eq!(callback.wait("s", || false), Err(Error::SignInCancelled));
    }
}
