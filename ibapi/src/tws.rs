//! Connections to paper TWS: the settings read from the environment, the probe client ids, and
//! the account check every connection passes before a probe sends anything.

use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use ibapi::client::blocking;
use ibapi::notices::NoticeStream;
use ibapi::{Client, ClientBuilder, Error};

use crate::run::Run;

/// The API client ids the probes use.
pub const CLIENT_IDS: RangeInclusive<i32> = 898..=932;

/// Paper TWS and paper IB Gateway. The live ports are refused.
const PAPER_PORTS: [u16; 2] = [7497, 4002];

const ACCOUNT_VARIABLE: &str = "TWS_ACCOUNT";
const PORT_VARIABLE: &str = "TWS_PORT";
/// Raw captures of the library hold the account code and the user name.
const CAPTURE_VARIABLES: [&str; 2] = ["IBAPI_RECORDING_DIR", "IBAPI_RAW_CAPTURE_DIR"];

/// The paper account code, after checking every setting that could make a run unsafe.
pub fn account_from_environment() -> Result<String, String> {
    if let Some(name) = CAPTURE_VARIABLES
        .iter()
        .find(|name| std::env::var_os(name).is_some())
    {
        return Err(format!(
            "unset {name}: a raw capture would hold the account code"
        ));
    }
    parse_port(std::env::var(PORT_VARIABLE).ok().as_deref())?;
    std::env::var(ACCOUNT_VARIABLE)
        .ok()
        .filter(|code| is_paper_code(code))
        .ok_or_else(|| {
            format!("set {ACCOUNT_VARIABLE} to the paper account code (DU followed by digits)")
        })
}

fn parse_port(value: Option<&str>) -> Result<u16, String> {
    let Some(value) = value else {
        return Ok(PAPER_PORTS[0]);
    };
    value
        .parse()
        .ok()
        .filter(|port| PAPER_PORTS.contains(port))
        .ok_or_else(|| format!("{PORT_VARIABLE} must be a paper port, {PAPER_PORTS:?}"))
}

/// `DU` followed by at least one digit and nothing else.
fn is_paper_code(code: &str) -> bool {
    code.strip_prefix("DU")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

pub fn port() -> u16 {
    parse_port(std::env::var(PORT_VARIABLE).ok().as_deref()).unwrap_or(PAPER_PORTS[0])
}

pub fn address() -> String {
    format!("127.0.0.1:{}", port())
}

/// A builder for `client_id`; finish with [`connect_built`] so the account check runs.
pub fn builder(run: &Run, client_id: i32) -> ClientBuilder {
    check_id(run, client_id);
    Client::builder().address(address()).client_id(client_id)
}

pub async fn connect(run: &Run, client_id: i32) -> Result<Client, Error> {
    connect_built(run, builder(run, client_id)).await
}

pub async fn connect_built(run: &Run, builder: ClientBuilder) -> Result<Client, Error> {
    let client = builder.connect().await?;
    check_account(
        run,
        client.client_id(),
        client.handshake_managed_accounts(),
        client.server_version(),
    );
    Ok(client)
}

/// Connects a client that only listens, so it can hold an id outside the probe range.
pub async fn connect_listener(run: &Run, client_id: i32) -> Result<Client, Error> {
    let builder = Client::builder().address(address()).client_id(client_id);
    connect_built(run, builder).await
}

/// The API settings that change what a client sees: the Master API client ID, and whether API
/// orders bypass the order precautions. `None` where TWS reports none.
pub async fn api_settings(client: &Client) -> Result<(Option<i32>, Option<bool>), Error> {
    let api = client.config().await?.api.unwrap_or_default();
    Ok((
        api.settings.and_then(|s| s.master_client_id),
        api.precautions.and_then(|p| p.bypass_order_precautions),
    ))
}

/// Connects once a second until it works or `limit` passes; for after a TWS restart.
pub async fn connect_retrying(run: &Run, client_id: i32, limit: Duration) -> Result<Client, Error> {
    let deadline = Instant::now() + limit;
    loop {
        match connect(run, client_id).await {
            Ok(client) => return Ok(client),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(e) => run.line("tws", format!("connect client {client_id}: {e}")),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Connects with a notice stream bound before the handshake, so notices TWS sends during it
/// (farm states, 1100) are seen.
pub async fn connect_with_notices(
    run: &Run,
    client_id: i32,
) -> Result<(Client, NoticeStream), Error> {
    connect_built_with_notices(run, builder(run, client_id)).await
}

pub async fn connect_built_with_notices(
    run: &Run,
    builder: ClientBuilder,
) -> Result<(Client, NoticeStream), Error> {
    let (client, notices) = builder.connect_with_notice_stream().await?;
    check_account(
        run,
        client.client_id(),
        client.handshake_managed_accounts(),
        client.server_version(),
    );
    Ok((client, notices))
}

/// The blocking client; connect it from a blocking thread.
pub fn connect_blocking(run: &Run, client_id: i32) -> Result<blocking::Client, Error> {
    check_id(run, client_id);
    let client = blocking::Client::builder()
        .address(address())
        .client_id(client_id)
        .connect()?;
    check_account(
        run,
        client.client_id(),
        client.handshake_managed_accounts(),
        client.server_version(),
    );
    Ok(client)
}

fn check_id(run: &Run, client_id: i32) {
    if !CLIENT_IDS.contains(&client_id) {
        run.line(
            "guard",
            format!("STOP: client id {client_id} is outside {CLIENT_IDS:?}; nothing was sent"),
        );
        std::process::exit(2);
    }
}

/// Stops the process unless TWS manages exactly the one account in `TWS_ACCOUNT`.
fn check_account(run: &Run, client_id: i32, accounts: &[String], server_version: i32) {
    if !is_only(accounts, run.account()) {
        run.line("guard", format!("STOP: client {client_id}: TWS manages {} account(s), not exactly the paper account in {ACCOUNT_VARIABLE}; no order was sent", accounts.len()));
        std::process::exit(2);
    }
    run.line("tws", format!("client {client_id} connected to port {}, server version {server_version}, paper account verified", port()));
}

fn is_only(accounts: &[String], expected: &str) -> bool {
    matches!(accounts, [only] if only == expected && is_paper_code(only))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paper_ports() {
        assert_eq!(parse_port(None), Ok(7497));
        assert_eq!(parse_port(Some("4002")), Ok(4002));
        for refused in ["7496", "4001", "0", "paper"] {
            assert!(parse_port(Some(refused)).is_err(), "{refused}");
        }
    }

    #[test]
    fn exactly_the_one_paper_account() {
        let paper = format!("DU{}", 1);
        let other = format!("DU{}", 2);
        assert!(is_only(std::slice::from_ref(&paper), &paper));
        assert!(!is_only(&[paper.clone(), other.clone()], &paper));
        assert!(!is_only(&[other], &paper));
        assert!(!is_only(&[], &paper));
        assert!(!is_only(&["U1".to_string()], "U1"));
    }
}
