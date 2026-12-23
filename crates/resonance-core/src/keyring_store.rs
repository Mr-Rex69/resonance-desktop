use anyhow::{Context, Result};
use keyring::Entry;

use crate::config::SERVICE_NAME;

fn entry(username: &str) -> Result<Entry> {
    Entry::new(SERVICE_NAME, username).context("failed to initialize OS keyring entry")
}

pub fn set_token(username: &str, token: &str) -> Result<()> {
    entry(username)?
        .set_password(token)
        .context("failed to store token in OS keyring")
}

pub fn get_token(username: &str) -> Result<Option<String>> {
    match entry(username)?.get_password() {
        Ok(token) if !token.is_empty() => Ok(Some(token)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("failed to read token from OS keyring"),
    }
}

pub fn delete_token(username: &str) -> Result<()> {
    match entry(username)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err).context("failed to delete token from OS keyring"),
    }
}
