use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::template::{ParameterKind, RoutineDefinition, valid_id};

const FORMAT: u32 = 1;
const MAX_FILE_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Application {
    pub name: String,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    pub platform: String,
    pub app_version: Option<String>,
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutineSummary {
    pub id: String,
    pub app: String,
    pub purpose: String,
    pub entry: String,
    pub parameters: std::collections::BTreeMap<String, ParameterKind>,
    pub revision: u32,
    pub verified_on: Verification,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedRoutine {
    format: u32,
    pub(super) app: Application,
    pub(super) definition: RoutineDefinition,
    pub(super) revision: u32,
    pub(super) verified_on: Verification,
}

impl SavedRoutine {
    pub(super) fn new(
        app: Application,
        definition: RoutineDefinition,
        verified_on: Verification,
    ) -> Self {
        Self {
            format: FORMAT,
            app,
            definition,
            revision: 1,
            verified_on,
        }
    }

    pub(super) fn summary(&self) -> RoutineSummary {
        RoutineSummary {
            id: self.definition.id.clone(),
            app: self.app.name.clone(),
            purpose: self.definition.purpose.clone(),
            entry: self.definition.entry.clone(),
            parameters: self.definition.parameters.clone(),
            revision: self.revision,
            verified_on: self.verified_on.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct Catalog(Option<PathBuf>);

impl Catalog {
    pub(super) fn local() -> Self {
        Self(
            directories::ProjectDirs::from("", "", "morpheus")
                .map(|dirs| dirs.data_local_dir().join("computer").join("routines")),
        )
    }

    pub(super) fn at(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn root(&self) -> Result<&Path, String> {
        self.0
            .as_deref()
            .ok_or("the local computer routine directory is unavailable".into())
    }

    fn path(&self, id: &str) -> Result<PathBuf, String> {
        if !valid_id(id) {
            return Err("invalid routine ID".into());
        }
        Ok(self.root()?.join(format!("{id}.json")))
    }

    pub(super) fn load(&self, id: &str) -> Result<Option<SavedRoutine>, String> {
        let path = self.path(id)?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(format!("catalog entry {id:?} must be a regular file")),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("inspect routine {id:?}: {error}")),
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("open routine {id:?}: {error}")),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("read routine {id:?}: {error}"))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!(
                "routine {id:?} exceeds the catalog file size limit"
            ));
        }
        let routine: SavedRoutine = serde_json::from_slice(&bytes)
            .map_err(|error| format!("decode routine {id:?}: {error}"))?;
        if routine.format != FORMAT || routine.definition.id != id || routine.revision == 0 {
            return Err(format!(
                "unsupported or inconsistent catalog entry for {id:?}"
            ));
        }
        Ok(Some(routine))
    }

    pub(super) fn list(&self, app: Option<&str>) -> Result<Vec<RoutineSummary>, String> {
        let entries = match fs::read_dir(self.root()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("read computer routine catalog: {error}")),
        };
        let mut summaries = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| format!("read computer routine entry: {error}"))?
                .path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|id| valid_id(id))
                && let Some(routine) = self.load(id)?
                && app.is_none_or(|app| routine.app.name.eq_ignore_ascii_case(app.trim()))
            {
                summaries.push(routine.summary());
            }
        }
        summaries.sort_unstable_by(|a, b| (&a.app, &a.id).cmp(&(&b.app, &b.id)));
        Ok(summaries)
    }

    pub(super) fn check_revision(&self, id: &str, expected: Option<u32>) -> Result<(), String> {
        if self.load(id)?.map(|routine| routine.revision) != expected {
            return Err(format!(
                "the catalog entry for {id:?} changed. Read the catalog again."
            ));
        }
        Ok(())
    }

    pub(super) fn save(&self, routine: &SavedRoutine, expected: Option<u32>) -> Result<(), String> {
        let root = self.root()?;
        fs::create_dir_all(root)
            .map_err(|error| format!("create computer routine catalog: {error}"))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(".write-lock"))
            .map_err(|error| format!("open catalog lock: {error}"))?;
        lock.lock()
            .map_err(|error| format!("lock routine catalog: {error}"))?;
        self.check_revision(&routine.definition.id, expected)?;
        let mut tmp = tempfile::NamedTempFile::new_in(root)
            .map_err(|error| format!("stage routine: {error}"))?;
        let json = serde_json::to_vec_pretty(routine).map_err(|error| error.to_string())?;
        if json.len() as u64 > MAX_FILE_BYTES {
            return Err("the routine template exceeds the catalog file size limit".into());
        }
        tmp.write_all(&json)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|error| format!("write routine: {error}"))?;
        tmp.persist(self.path(&routine.definition.id)?)
            .map_err(|error| format!("publish routine: {}", error.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_atomically_publishes_revisions_and_refuses_stale_writers() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::at(dir.path().to_path_buf());
        assert!(catalog.list(None).unwrap().is_empty());
        assert!(catalog.load("../example").is_err());
        let mut saved = SavedRoutine::new(
            Application {
                name: "Test app".into(),
                executable: "/example".into(),
            },
            super::super::template::tests::example(),
            Verification {
                platform: "linux".into(),
                app_version: None,
                locale: None,
            },
        );
        catalog.save(&saved, None).unwrap();
        assert!(catalog.save(&saved, None).is_err());
        saved.revision = 2;
        catalog.save(&saved, Some(1)).unwrap();
        assert!(catalog.save(&saved, Some(1)).is_err());
        assert!(catalog.list(Some("Other")).unwrap().is_empty());
        assert_eq!(catalog.list(Some("test app")).unwrap()[0].revision, 2);
    }
}
