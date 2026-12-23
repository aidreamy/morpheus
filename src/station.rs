//! Station configuration and the desktop index of remote session references.

use std::{collections::BTreeMap, fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::session::store::SessionSummary;

pub const LOCAL: &str = "local";
pub type Stations = BTreeMap<String, Station>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Station {
    pub name: String,
    pub url: Url,
    /// Name of the environment variable containing the bearer credential.
    pub token_env: String,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_')
}

fn validate(stations: &Stations) -> Result<(), String> {
    for (id, station) in stations {
        if !valid_id(id) || id == LOCAL {
            return Err(format!("Invalid Station ID '{id}'"));
        }
        if station.name.trim().is_empty() || station.token_env.trim().is_empty() {
            return Err(format!(
                "Station '{id}' requires a name and a token environment variable"
            ));
        }
        let url = &station.url;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(format!(
                "Station '{id}' requires an HTTPS URL without credentials, query or fragment"
            ));
        }
    }
    Ok(())
}

pub fn parse(json: &str) -> Result<Stations, String> {
    let stations =
        serde_json::from_str(json).map_err(|error| format!("Invalid Stations: {error}"))?;
    validate(&stations)?;
    Ok(stations)
}

pub fn configured() -> Result<Stations, String> {
    let mut stations = crate::setup::Setup::load().stations;
    match std::env::var("MORPHEUS_STATIONS") {
        Ok(json) => stations.extend(parse(&json)?),
        Err(std::env::VarError::NotPresent) => {}
        Err(error) => return Err(format!("MORPHEUS_STATIONS: {error}")),
    }
    validate(&stations)?;
    Ok(stations)
}

pub fn session_key(station: &str, session: &str) -> String {
    format!("remote:{station}:{session}")
}

pub fn split_key(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("remote:")?.split_once(':')
}

fn index_path(id: &str) -> PathBuf {
    crate::setup::data_dir_override()
        .join("station-index")
        .join(format!("{id}.json"))
}

/// The desktop index keeps summaries only. Resolve labels from the current
/// configuration so renaming a Station also renames its history entries.
pub fn remote_rows() -> Vec<SessionSummary> {
    let Ok(files) = fs::read_dir(crate::setup::data_dir_override().join("station-index")) else {
        return Vec::new();
    };
    let stations = configured().unwrap_or_default();
    let mut rows = Vec::new();
    for file in files.flatten() {
        let path = file.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|id| valid_id(id))
        else {
            continue;
        };
        match read_index(&path) {
            Ok(summaries) => {
                let name = stations.get(id).map_or(id, |station| &station.name);
                rows.extend(summaries.into_iter().map(|mut summary| {
                    summary.session_id = session_key(id, &summary.session_id);
                    summary.title = format!("[{name}] {}", summary.title);
                    summary
                }));
            }
            Err(error) => log::warn!("Station index {}: {error}", path.display()),
        }
    }
    rows.sort_by(compare_rows);
    rows
}

fn read_index(path: &std::path::Path) -> io::Result<Vec<SessionSummary>> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

pub(crate) fn update_index(id: &str, rows: Vec<SessionSummary>, replace: bool) -> io::Result<()> {
    if !valid_id(id) || id == LOCAL {
        return Err(io::Error::other("Invalid remote Station ID"));
    }
    let path = index_path(id);
    let dir = path.parent().expect("Station index directory");
    fs::create_dir_all(dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut by_id = BTreeMap::new();
    if !replace {
        by_id.extend(
            read_index(&path)?
                .into_iter()
                .map(|row| (row.session_id.clone(), row)),
        );
    }
    by_id.extend(rows.into_iter().map(|row| (row.session_id.clone(), row)));
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file(), &by_id.into_values().collect::<Vec<_>>())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub fn session_rows(mut local: Vec<SessionSummary>) -> Vec<SessionSummary> {
    let remote = remote_rows();
    if remote.is_empty() {
        return local;
    }
    for row in &mut local {
        row.title = local_title(&row.title);
    }
    local.extend(remote);
    local.sort_by(compare_rows);
    local
}

pub fn local_title(title: &str) -> String {
    format!("[Local] {title}")
}

pub fn compare_rows(a: &SessionSummary, b: &SessionSummary) -> std::cmp::Ordering {
    b.created_at
        .cmp(&a.created_at)
        .then_with(|| b.session_id.cmp(&a.session_id))
}

pub fn choices() -> Result<Vec<(String, String)>, String> {
    let mut choices = vec![(LOCAL.into(), "Local".into())];
    choices.extend(
        configured()?
            .into_iter()
            .map(|(id, station)| (id.clone(), format!("{} · {id}", station.name))),
    );
    Ok(choices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_identity_comes_from_the_key() {
        let first = parse(
            r#"{"my-vps":{"name":"Old name","url":"https://old.test","token_env":"MY_TOKEN"}}"#,
        )
        .unwrap();
        let second = parse(
            r#"{"my-vps":{"name":"New name","url":"https://new.test","token_env":"MY_TOKEN"}}"#,
        )
        .unwrap();
        assert_eq!(
            first.keys().collect::<Vec<_>>(),
            second.keys().collect::<Vec<_>>()
        );
        assert_eq!(split_key("remote:my-vps:123"), Some(("my-vps", "123")));
        assert!(
            parse(
                r#"{"local":{"name":"Reserved","url":"https://new.test","token_env":"MY_TOKEN"}}"#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"{"my-vps":{"name":"Bad URL","url":"http://new.test","token_env":"MY_TOKEN"}}"#
            )
            .is_err()
        );
    }
}
