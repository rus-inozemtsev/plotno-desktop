//! HTTP clients for the auth service and for the services of the apps.
//!
//! @see https://docs.rs/ureq/latest/ureq/struct.Agent.html
//! @see https://docs.rs/ureq/latest/ureq/config/struct.ConfigBuilder.html

use std::{sync::LazyLock, time::Duration};

use ureq::Agent;

/// Longest duration of a connection and of a request without a file.
const TIMEOUT: Duration = Duration::from_secs(20);

/// HTTP client for requests without files.
pub static CLIENT: LazyLock<Agent> = LazyLock::new(|| create_client(TIMEOUT));

/// Creates an HTTP client. Answers with an error status are returned as usual answers.
///
/// - limits the time of the connection and of the whole request
/// - turns off the redirects
pub fn create_client(timeout: Duration) -> Agent {
    Agent::config_builder()
        .timeout_connect(Some(TIMEOUT))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}
