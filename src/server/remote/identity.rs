//! Persisted station identity: one installation ID and one workspace binding.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StationIdentity {
    pub installation_id: String,
    pub workspace_id: String,
}

pub(super) fn persistent_id(data_dir: &Path, filename: &str) -> io::Result<String> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join(filename);
    match std::fs::read_to_string(&path) {
        Ok(id) => return parse_identity(&id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut bytes = [0u8; 16];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("could not generate a station identity"))?;
    let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let stored = publish_once(data_dir, &path, format!("{id}\n").as_bytes())?;
    parse_identity(&stored)
}

pub(super) fn bind_workspace(directory: &Path, workspace: &Path) -> io::Result<()> {
    let bytes = serde_json::to_vec(workspace).map_err(io::Error::other)?;
    let stored = publish_once(directory, &directory.join("station-workspace"), &bytes)?;
    let bound: PathBuf = serde_json::from_str(&stored).map_err(io::Error::other)?;
    if bound == workspace {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "station history directory belongs to another workspace",
        ))
    }
}

fn publish_once(directory: &Path, path: &Path, bytes: &[u8]) -> io::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(value) => return Ok(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(path) {
        Ok(_) => String::from_utf8(bytes.to_vec()).map_err(io::Error::other),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            std::fs::read_to_string(path)
        }
        Err(error) => Err(error.error),
    }
}

fn parse_identity(value: &str) -> io::Result<String> {
    let id = value.trim();
    if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(id.to_owned())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid station identity",
        ))
    }
}
