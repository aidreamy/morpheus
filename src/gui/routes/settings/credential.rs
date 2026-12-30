use aiface::connector::invalidate_api_key;
use keyring::{Entry, Error};
use morpheus::{KEYRING_SERVICE, mcp::auth, setup::SetupLock};

pub(super) enum Account {
    Mcp(String),
    Provider(String),
    Station(String),
}

impl Account {
    fn entry(&self) -> Result<Entry, String> {
        match self {
            Self::Mcp(name) => auth::keyring_entry(name).map_err(|error| error.to_string()),
            Self::Provider(env) => {
                Entry::new(KEYRING_SERVICE, env).map_err(|error| error.to_string())
            }
            Self::Station(credential_ref) => {
                morpheus::setup::stations::validate_credential_ref(credential_ref)?;
                Entry::new(KEYRING_SERVICE, credential_ref).map_err(|error| error.to_string())
            }
        }
    }
}

pub(super) struct Update {
    pub(super) account: Account,
    pub(super) secret: Option<String>,
    pub(super) previous_account: Option<String>,
}

pub(super) struct Pending {
    account: Account,
    previous_account: Option<String>,
    previous_password: Option<Option<String>>,
}

impl Update {
    pub(super) fn begin(self, _lock: &SetupLock) -> Result<Pending, String> {
        let apply = || -> Result<_, String> {
            let secret = match (&self.secret, &self.previous_account) {
                (Some(secret), _) => Some(secret.clone()),
                (None, Some(env)) => {
                    let entry =
                        Entry::new(KEYRING_SERVICE, env).map_err(|error| error.to_string())?;
                    stored_password(&entry).map_err(|error| error.to_string())?
                }
                (None, None) => None,
            };
            let mut previous_password = None;
            if let Some(secret) = secret {
                let entry = self.account.entry()?;
                previous_password =
                    Some(stored_password(&entry).map_err(|error| error.to_string())?);
                entry
                    .set_password(&secret)
                    .map_err(|error| error.to_string())?;
            }
            Ok(previous_password)
        };
        let previous_password = apply().map_err(|error| {
            format!("Could not update the API key in the OS keyring ({error}).")
        })?;
        Ok(Pending {
            account: self.account,
            previous_account: self.previous_account,
            previous_password,
        })
    }
}

impl Pending {
    pub(super) fn rollback(self) -> Result<(), String> {
        let result = match self.previous_password {
            Some(previous) => self.account.entry().and_then(|entry| match previous {
                Some(secret) => entry
                    .set_password(&secret)
                    .map_err(|error| error.to_string()),
                None => delete(&entry).map_err(|error| error.to_string()),
            }),
            None => Ok(()),
        };
        if let Account::Provider(env) = self.account {
            invalidate_api_key(&env);
        }
        result
    }

    pub(super) fn finish(self) -> Result<(), String> {
        if let Account::Provider(env) = self.account {
            invalidate_api_key(&env);
        }
        if let Some(old) = self.previous_account {
            invalidate_api_key(&old);
            Entry::new(KEYRING_SERVICE, &old)
                .and_then(|entry| delete(&entry))
                .map_err(|error| {
                    format!("Provider saved. Could not delete the old stored key ({error}).")
                })?;
        }
        Ok(())
    }
}

fn stored_password(entry: &Entry) -> Result<Option<String>, Error> {
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    }
}

fn delete(entry: &Entry) -> Result<(), Error> {
    match entry.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    }
}
