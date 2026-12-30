//! Saved station identities and their credential references.

use std::collections::HashSet;
use std::sync::Arc;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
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
    /// Optional PEM CA bundle for a private trust anchor. Empty uses the
    /// operating system trust store.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ca_certificate: String,
}

/// One selectable station row. Stored credentials are never included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationRow {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub is_default: bool,
}

/// Raw text fields from the station Settings form.
pub struct StationFields<'a> {
    pub label: &'a str,
    pub id: &'a str,
    pub endpoint: &'a str,
    pub installation_id: &'a str,
    pub workspace_id: &'a str,
    pub ca_certificate: &'a str,
}

impl Stations {
    /// Rows for the station picker: the local station plus each configured
    /// remote profile, with its capabilities and endpoint.
    pub fn rows(&self) -> impl Iterator<Item = StationRow> + '_ {
        let remote_capabilities = remote_capability_summary();
        std::iter::once(StationRow {
            id: LOCAL_STATION.into(),
            label: "Local".into(),
            detail: "Execution on this machine".into(),
            is_default: self.default == LOCAL_STATION,
        })
        .chain(self.remote.iter().map(move |station| {
            let endpoint = station
                .endpoint_url()
                .map(|url| url.to_string())
                .unwrap_or_else(|_| "Invalid endpoint".into());
            let label: String = station
                .label
                .chars()
                .filter(|ch| !ch.is_control())
                .collect();
            StationRow {
                id: station.id.clone(),
                label,
                detail: format!("{remote_capabilities} · {endpoint}"),
                is_default: self.default == station.id,
            }
        }))
    }

    /// Stable keyring account name for a station ID. Kept out of the
    /// provider-key namespace (`ENV_VAR` names) by the `station:` prefix.
    #[must_use]
    pub fn credential_ref_for(id: &str) -> String {
        format!("station:{id}")
    }

    /// Build and validate one remote station from the Settings form fields.
    /// `editing` keeps the existing credential reference when an entry is
    /// renamed; a new entry derives its keyring account from its ID.
    pub fn validate_station_fields(
        &self,
        fields: StationFields<'_>,
        editing: Option<usize>,
    ) -> Result<RemoteStation, String> {
        let id = fields.id.trim();
        let credential_ref = editing
            .and_then(|index| self.remote.get(index))
            .map_or_else(
                || Self::credential_ref_for(id),
                |station| station.credential_ref.clone(),
            );
        let station = RemoteStation {
            id: id.to_string(),
            label: fields.label.trim().to_string(),
            endpoint: fields.endpoint.trim().to_string(),
            identity: StationIdentity {
                installation_id: fields.installation_id.trim().to_string(),
                workspace_id: fields.workspace_id.trim().to_string(),
            },
            credential_ref,
            ca_certificate: fields.ca_certificate.trim().to_string(),
        };
        station.validate_fields()?;
        if self
            .remote
            .iter()
            .enumerate()
            .any(|(index, other)| Some(index) != editing && other.id == station.id)
        {
            return Err(format!("Invalid or duplicate station ID '{}'.", station.id));
        }
        if self.remote.iter().enumerate().any(|(index, other)| {
            Some(index) != editing && other.credential_ref == station.credential_ref
        }) {
            return Err(format!(
                "Station '{}' reuses a credential reference.",
                station.id
            ));
        }
        Ok(station)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut ids = HashSet::from([LOCAL_STATION]);
        let mut credential_refs = HashSet::new();
        for station in &self.remote {
            station.validate_fields()?;
            if !ids.insert(station.id.as_str()) {
                return Err(format!("Invalid or duplicate station ID '{}'.", station.id));
            }
            if !credential_refs.insert(station.credential_ref.as_str()) {
                return Err(format!(
                    "Station '{}' reuses a credential reference.",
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

impl RemoteStation {
    fn validate_fields(&self) -> Result<(), String> {
        if self.id.is_empty()
            || self.id == LOCAL_STATION
            || !self.id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            return Err(format!("Invalid or duplicate station ID '{}'.", self.id));
        }
        if self.label.trim().is_empty() || self.label.chars().any(char::is_control) {
            return Err(format!("Station '{}' needs a valid label.", self.id));
        }
        self.endpoint_url()?;
        for identity in [&self.identity.installation_id, &self.identity.workspace_id] {
            if identity.len() != 32
                || !identity
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                return Err(format!(
                    "Station '{}' has an invalid server identity.",
                    self.id
                ));
            }
        }
        validate_credential_ref(&self.credential_ref)
            .map_err(|_| format!("Station '{}' needs a credential reference.", self.id))?;
        if self.ca_certificate.chars().any(char::is_control) {
            return Err(format!(
                "Station '{}' has an invalid CA certificate path.",
                self.id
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

    /// Build the TLS client configuration for this station: the operating
    /// system trust store plus the profile's optional PEM CA bundle.
    pub fn tls_client_config(&self) -> Result<rustls::ClientConfig, String> {
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for certificate in native.certs {
            let _ = roots.add(certificate);
        }
        let ca_path = self.ca_certificate.trim();
        if !ca_path.is_empty() {
            let certificates = CertificateDer::pem_file_iter(ca_path)
                .map_err(|error| {
                    format!(
                        "Station '{}' cannot read the CA certificate: {error}",
                        self.id
                    )
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| {
                    format!(
                        "Station '{}' has an invalid CA certificate: {error}",
                        self.id
                    )
                })?;
            if certificates.is_empty() {
                return Err(format!(
                    "Station '{}' CA certificate file has no certificates.",
                    self.id
                ));
            }
            for certificate in certificates {
                roots.add(certificate).map_err(|error| {
                    format!(
                        "Station '{}' has an invalid CA certificate: {error}",
                        self.id
                    )
                })?;
            }
        }
        if roots.is_empty() {
            return Err(format!(
                "Station '{}' has no trusted TLS roots; configure a CA certificate or install system roots.",
                self.id
            ));
        }
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("Station '{}' TLS setup failed: {error}", self.id))
        .map(|builder| builder.with_root_certificates(roots).with_no_client_auth())
    }
}

/// Minimum bearer-token length accepted by the WSS station listener.
pub const MIN_TOKEN_LEN: usize = 32;

/// Validate a station bearer token with the same rule the server enforces.
pub fn validate_token(token: &str) -> Result<(), String> {
    if token.len() >= MIN_TOKEN_LEN
        && token.len() <= 512
        && token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        Ok(())
    } else {
        Err("The station token must contain 32–512 printable non-space ASCII bytes.".into())
    }
}

/// Validate that a keyring account belongs to the station namespace and
/// cannot address a provider or MCP credential that shares the same service.
pub fn validate_credential_ref(credential_ref: &str) -> Result<(), String> {
    let name = credential_ref.strip_prefix("station:").ok_or_else(|| {
        "Station credential references must use the station: namespace.".to_string()
    })?;
    if name.is_empty() || credential_ref.chars().any(char::is_control) {
        return Err("Station credential references must use the station: namespace.".to_string());
    }
    Ok(())
}

/// Store a station token in the OS keyring. The token never goes to
/// `setup.json`.
pub fn store_credential(credential_ref: &str, token: &str) -> Result<(), String> {
    validate_credential_ref(credential_ref)?;
    validate_token(token)?;
    let entry = keyring::Entry::new(crate::KEYRING_SERVICE, credential_ref)
        .map_err(|error| format!("Could not open the station credential: {error}"))?;
    entry
        .set_password(token)
        .map_err(|error| format!("Could not store the station token: {error}"))
}

/// Load a station token from the OS keyring. `Ok(None)` means no credential
/// was stored yet.
#[allow(dead_code)]
pub fn load_credential(credential_ref: &str) -> Result<Option<String>, String> {
    validate_credential_ref(credential_ref)?;
    let entry = keyring::Entry::new(crate::KEYRING_SERVICE, credential_ref)
        .map_err(|error| format!("Could not open the station credential: {error}"))?;
    match entry.get_password() {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(format!("Could not read the station token: {error}")),
    }
}

/// Remove a station token from the OS keyring (idempotent).
#[allow(dead_code)]
pub fn forget_credential(credential_ref: &str) -> Result<(), String> {
    validate_credential_ref(credential_ref)?;
    let entry = keyring::Entry::new(crate::KEYRING_SERVICE, credential_ref)
        .map_err(|error| format!("Could not open the station credential: {error}"))?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(format!("Could not delete the station token: {error}")),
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
            credential_ref: "station:team".into(),
            ca_certificate: String::new(),
        }
    }

    #[test]
    fn picker_rows_mark_the_default_and_hide_credential_references() {
        let mut stations = Stations::default();
        stations.remote.push(team_station());
        let rows: Vec<StationRow> = stations.rows().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, LOCAL_STATION);
        assert_eq!(rows[0].label, "Local");
        assert!(rows[0].is_default);
        assert_eq!(rows[1].label, "Team workspace");
        assert!(rows[1].detail.contains("History, edits, and turns"));
        assert!(!rows[1].detail.contains("History only"));
        assert!(rows[1].detail.contains("wss://team.example/rpc"));
        assert!(!rows[1].is_default);
        assert!(!rows[1].detail.contains("station:team"));

        stations.default = "team".into();
        let rows: Vec<StationRow> = stations.rows().collect();
        assert!(!rows[0].is_default);
        assert!(rows[1].is_default);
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
                    "credential_ref": "station:team"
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

    #[test]
    fn token_validation_matches_the_server_rule() {
        assert!(validate_token(&"a".repeat(32)).is_ok());
        assert!(validate_token(&"a".repeat(512)).is_ok());
        assert!(validate_token(&"a".repeat(31)).is_err());
        assert!(validate_token(&"a".repeat(513)).is_err());
        assert!(validate_token(&format!("{} ", "a".repeat(32))).is_err());
        assert!(validate_token(&format!("{}\n", "a".repeat(32))).is_err());
    }

    #[test]
    fn duplicate_credential_references_are_rejected() {
        let mut stations = Stations::default();
        stations.remote.push(team_station());
        let mut other = team_station();
        other.id = "other".into();
        other.label = "Other".into();
        stations.remote.push(other);
        assert!(stations.validate().is_err());
        stations.remote[1].credential_ref = "station:other".into();
        stations.validate().unwrap();
    }

    #[test]
    fn station_credentials_stay_in_the_station_namespace() {
        assert!(validate_credential_ref("station:team").is_ok());
        for invalid in [
            "team",
            "station:",
            "ANTHROPIC_API_KEY",
            "station:team\n",
            "station:team\0",
        ] {
            assert!(
                validate_credential_ref(invalid).is_err(),
                "{invalid:?} must be rejected"
            );
        }
    }

    #[test]
    fn station_form_distinguishes_duplicate_ids_from_shared_credentials() {
        let mut stations = Stations::default();
        stations.remote.push(team_station());
        let installation_id = "0".repeat(32);
        let workspace_id = "1".repeat(32);
        let duplicate_id = stations.validate_station_fields(
            StationFields {
                label: "Duplicate",
                id: "team",
                endpoint: "wss://other.example/rpc",
                installation_id: &installation_id,
                workspace_id: &workspace_id,
                ca_certificate: "",
            },
            None,
        );
        assert!(duplicate_id.unwrap_err().contains("duplicate station ID"));

        let mut shared = team_station();
        shared.id = "other".into();
        shared.label = "Other".into();
        assert!(
            validate_credential_ref(&shared.credential_ref).is_ok(),
            "the shared credential itself is valid; uniqueness is station-level"
        );
        stations.remote.push(shared);
        let error = stations.validate().unwrap_err();
        assert!(error.contains("reuses a credential reference"), "{error}");
    }

    #[test]
    fn tls_config_accepts_a_private_ca_bundle() {
        let rcgen::CertifiedKey { cert, .. } =
            rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ca.pem");
        std::fs::write(&path, cert.pem()).unwrap();
        let mut station = team_station();
        station.ca_certificate = path.display().to_string();
        station.tls_client_config().unwrap();

        station.ca_certificate = dir.path().join("missing.pem").display().to_string();
        assert!(station.tls_client_config().is_err());
    }
}
