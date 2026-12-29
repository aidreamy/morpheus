//! Saved station identities and their credential references.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::server::StationIdentity;

pub const LOCAL_STATION: &str = "local";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stations {
    pub default: String,
    pub remote: Vec<RemoteStation>,
}

impl Default for Stations {
    fn default() -> Self {
        Self {
            default: LOCAL_STATION.into(),
            remote: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStation {
    pub id: String,
    pub label: String,
    pub endpoint: String,
    pub identity: StationIdentity,
    /// Name of the OS keyring entry, without its secret value.
    pub credential_ref: String,
}

impl Stations {
    /// Labels for the Router views. Stored credentials are never displayed.
    pub fn router_rows(&self) -> impl Iterator<Item = String> + '_ {
        let role = |id: &str| {
            if id == self.default {
                " · Configured default"
            } else {
                ""
            }
        };
        let remote_capabilities = remote_capability_summary();
        std::iter::once(format!("Local · Execution{}", role(LOCAL_STATION))).chain(
            self.remote.iter().map(move |station| {
                let endpoint = station
                    .endpoint_url()
                    .map(|url| url.to_string())
                    .unwrap_or_else(|_| "Invalid endpoint".into());
                let label: String = station
                    .label
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .collect();
                format!(
                    "{label} · {remote_capabilities}{} · {endpoint}",
                    role(&station.id)
                )
            }),
        )
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut ids = HashSet::from([LOCAL_STATION]);
        for station in &self.remote {
            if !ids.insert(station.id.as_str())
                || station.id.is_empty()
                || !station.id.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'_')
                })
            {
                return Err(format!("Invalid or duplicate station ID '{}'.", station.id));
            }
            if station.label.trim().is_empty() || station.label.chars().any(char::is_control) {
                return Err(format!("Station '{}' needs a valid label.", station.id));
            }
            station.endpoint_url()?;
            for identity in [
                &station.identity.installation_id,
                &station.identity.workspace_id,
            ] {
                if identity.len() != 32
                    || !identity
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
                {
                    return Err(format!(
                        "Station '{}' has an invalid server identity.",
                        station.id
                    ));
                }
            }
            if station.credential_ref.trim().is_empty()
                || station.credential_ref.chars().any(char::is_control)
            {
                return Err(format!(
                    "Station '{}' needs a credential reference.",
                    station.id
                ));
            }
        }
        if !ids.contains(self.default.as_str()) {
            return Err(format!(
                "Default station '{}' is missing from setup.",
                self.default
            ));
        }
        Ok(())
    }
}

fn remote_capability_summary() -> String {
    let labels: Vec<&str> = crate::server::REMOTE_CAPABILITIES
        .iter()
        .map(|capability| match *capability {
            crate::server::CAPABILITY_HISTORY_READ => "History",
            crate::server::CAPABILITY_HISTORY_WRITE => "edits",
            crate::server::CAPABILITY_SESSION_EXECUTE => "turns",
            _ => "remote operations",
        })
        .collect();
    match labels.as_slice() {
        [] => "Remote".into(),
        [only] => (*only).to_owned(),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

impl RemoteStation {
    pub fn endpoint_url(&self) -> Result<Url, String> {
        Url::parse(&self.endpoint)
            .ok()
            .filter(|url| {
                url.scheme() == "wss"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or_else(|| {
                format!(
                    "Station '{}' needs a WSS endpoint without credentials, query, or fragment.",
                    self.id
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_without_stations_defaults_to_local() {
        let setup: crate::setup::Setup = serde_json::from_str("{}").unwrap();
        assert_eq!(setup.stations.default, LOCAL_STATION);
        assert!(setup.stations.remote.is_empty());
        setup.stations.validate().unwrap();
    }

    fn team_station() -> RemoteStation {
        RemoteStation {
            id: "team".into(),
            label: "Team workspace".into(),
            endpoint: "wss://team.example/rpc".into(),
            identity: StationIdentity {
                installation_id: "0".repeat(32),
                workspace_id: "1".repeat(32),
            },
            credential_ref: "morpheus-team".into(),
        }
    }

    #[test]
    fn router_rows_mark_the_default_and_hide_credential_references() {
        let mut stations = Stations::default();
        stations.remote.push(team_station());
        let rows: Vec<String> = stations.router_rows().collect();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with("Local"));
        assert!(rows[0].contains("Configured default"));
        assert!(rows[1].contains("Team workspace"));
        assert!(rows[1].contains("History, edits, and turns"));
        assert!(!rows[1].contains("History only"));
        assert!(rows[1].contains("wss://team.example/rpc"));
        assert!(!rows[1].contains("Configured default"));
        assert!(!rows[1].contains("morpheus-team"));

        stations.default = "team".into();
        let rows: Vec<String> = stations.router_rows().collect();
        assert!(!rows[0].contains("Configured default"));
        assert!(rows[1].contains("Configured default"));
    }

    #[test]
    fn remote_profiles_round_trip_and_validate_the_default() {
        let mut setup: crate::setup::Setup = serde_json::from_value(serde_json::json!({
            "stations": {
                "default": "team",
                "remote": [{
                    "id": "team",
                    "label": "Team workspace",
                    "endpoint": "wss://team.example/rpc",
                    "identity": {
                        "installation_id": "00000000000000000000000000000000",
                        "workspace_id": "11111111111111111111111111111111"
                    },
                    "credential_ref": "morpheus-team"
                }]
            }
        }))
        .unwrap();
        setup.stations.validate().unwrap();
        let round_trip: crate::setup::Setup =
            serde_json::from_value(serde_json::to_value(&setup).unwrap()).unwrap();
        assert_eq!(round_trip.stations, setup.stations);
        let baseline = crate::setup::Setup::default();
        let mut other_edit = baseline.clone();
        other_edit.telemetry = false;
        let merged = setup.merged_over(&baseline, other_edit);
        assert!(!merged.telemetry);
        assert_eq!(merged.stations, setup.stations);
        setup.stations.remote[0].endpoint = "wss://secret@team.example/rpc".into();
        assert!(setup.stations.validate().is_err());
        setup.stations.remote.clear();
        assert!(setup.stations.validate().is_err());
    }
}
