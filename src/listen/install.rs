//! Install published Whisper bundles and the Silero VAD model into the local
//! model cache.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use bzip2::read::BzDecoder;

use super::backend::{MODEL_DIR_ENV, cache_models_dir, is_complete, model_roots};
use super::speech::VAD_MODEL_FILE;

/// One published Whisper bundle the router can fetch.
#[derive(PartialEq, Eq)]
pub struct Bundle {
    /// Archive stem and the installed directory name.
    pub dir: &'static str,
    pub label: &'static str,
    /// Short copy shown beside the model in the download router.
    pub detail: &'static str,
}

/// Label shown for the shared Silero VAD model in the download router.
pub const VAD_LABEL: &str = "Silero VAD";
/// Short copy shown beside the VAD model in the download router.
pub const VAD_DETAIL: &str = "speech gate, rejects noise before recognition";
/// Release asset for Silero VAD.
pub const VAD_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx";

/// The bundles the download router offers, recommended first.
pub const BUNDLES: &[Bundle] = &[
    Bundle {
        dir: "sherpa-onnx-whisper-small",
        label: "Whisper Small",
        detail: "multilingual, recommended",
    },
    Bundle {
        dir: "sherpa-onnx-whisper-base",
        label: "Whisper Base",
        detail: "multilingual, faster",
    },
    Bundle {
        dir: "sherpa-onnx-whisper-tiny",
        label: "Whisper Tiny",
        detail: "multilingual, fastest",
    },
    Bundle {
        dir: "sherpa-onnx-whisper-medium",
        label: "Whisper Medium",
        detail: "multilingual, more accurate",
    },
];

impl Bundle {
    /// The release asset for this bundle.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/{}.tar.bz2",
            self.dir
        )
    }

    /// Whether the bundle is already unpacked and complete under `models`.
    #[must_use]
    pub fn is_installed(&self, models: &Path) -> bool {
        is_complete(&models.join(self.dir))
    }

    /// The installed directory for this bundle in any searched model root.
    #[must_use]
    pub fn installed_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = env::var_os(MODEL_DIR_ENV).filter(|value| !value.is_empty()) {
            let dir = PathBuf::from(dir);
            if dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == self.dir)
                && is_complete(&dir)
            {
                return Some(dir);
            }
        }
        model_roots()
            .into_iter()
            .map(|root| root.join(self.dir))
            .find(|path| is_complete(path))
    }

    /// Whether this bundle is installed in any searched model root.
    #[must_use]
    pub fn is_installed_anywhere(&self) -> bool {
        self.installed_dir().is_some()
    }
}

/// Fetch `bundle` into `models` and return the installed directory.
/// Attempt to install the optional Silero model in the shared cache as well.
///
/// `progress` receives `(downloaded_bytes, total_bytes)`, with zero for an unknown total.
pub fn download(
    bundle: &Bundle,
    models: &Path,
    progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    download_with_vad(bundle, models, &vad_models_dir(), progress)
}

fn download_with_vad(
    bundle: &Bundle,
    models: &Path,
    vad_models: &Path,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let installed = install_bundle(bundle, models, |archive| {
        fetch(bundle, archive, &mut progress)
    })?;
    if let Err(error) = download_vad(vad_models, &mut progress) {
        log::warn!("Whisper installed, but Silero VAD could not be installed: {error}");
    }
    Ok(installed)
}

/// Shared cache root for models that are not Whisper bundles, such as the
/// Silero VAD model. It intentionally ignores `MORPHEUS_WHISPER_MODEL_DIR`.
#[must_use]
pub fn vad_models_dir() -> PathBuf {
    cache_models_dir()
}

/// Whether the Silero VAD model is installed in `models`.
#[must_use]
pub fn is_vad_installed(models: &Path) -> bool {
    fs::metadata(models.join(VAD_MODEL_FILE)).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// Whether the Silero VAD model is installed in the shared cache.
#[must_use]
pub fn is_vad_installed_anywhere() -> bool {
    is_vad_installed(&vad_models_dir())
}

/// Fetch Silero VAD into `models` and return its path.
///
/// The download is staged in a temporary directory and renamed into place so
/// an interrupted transfer never leaves a half-written model in the cache.
pub fn download_vad(models: &Path, mut progress: impl FnMut(u64, u64)) -> Result<PathBuf, String> {
    fs::create_dir_all(models).map_err(|e| format!("could not create the model cache: {e}"))?;

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(models.join(format!(".{VAD_MODEL_FILE}.lock")))
        .map_err(|e| format!("could not open the VAD lock: {e}"))?;
    lock.lock()
        .map_err(|e| format!("could not lock the VAD model: {e}"))?;

    let dest = models.join(VAD_MODEL_FILE);
    if is_vad_installed(models) {
        return Ok(dest);
    }

    let staging =
        tempfile::tempdir_in(models).map_err(|e| format!("could not stage the VAD model: {e}"))?;
    let staged = staging.path().join(VAD_MODEL_FILE);
    fetch_url(VAD_URL, VAD_LABEL, &staged, &mut progress)?;
    if !fs::metadata(&staged).is_ok_and(|meta| meta.len() > 0) {
        return Err("the downloaded VAD model is empty".into());
    }

    if let Err(error) = fs::remove_file(&dest)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!(
            "could not replace the incomplete VAD model: {error}"
        ));
    }
    fs::rename(&staged, &dest).map_err(|e| format!("could not install the VAD model: {e}"))?;
    Ok(dest)
}

fn install_bundle(
    bundle: &Bundle,
    models: &Path,
    fetch_archive: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(models).map_err(|e| format!("could not create the model cache: {e}"))?;

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(models.join(format!(".{}.lock", bundle.dir)))
        .map_err(|e| format!("could not open the bundle lock: {e}"))?;
    lock.lock()
        .map_err(|e| format!("could not lock the speech bundle: {e}"))?;

    let dest = models.join(bundle.dir);
    if is_complete(&dest) {
        return Ok(dest);
    }

    let staging = tempfile::tempdir_in(models)
        .map_err(|e| format!("could not stage the speech bundle: {e}"))?;
    let archive = staging.path().join("bundle.tar.bz2");
    fetch_archive(&archive)?;
    unpack(&archive, staging.path())?;
    let extracted = staging.path().join(bundle.dir);
    if !is_complete(&extracted) {
        return Err("the downloaded archive is missing the bundle files".into());
    }

    if let Err(error) = fs::remove_dir_all(&dest)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!(
            "could not replace the incomplete speech bundle: {error}"
        ));
    }
    fs::rename(extracted, &dest).map_err(|e| format!("could not install the speech bundle: {e}"))?;
    Ok(dest)
}

/// Stream the release asset into `archive`, reporting progress about once per
/// mebibyte instead of on every socket read.
fn fetch(
    bundle: &Bundle,
    archive: &Path,
    progress: &mut impl FnMut(u64, u64),
) -> Result<(), String> {
    fetch_url(&bundle.url(), bundle.label, archive, progress)
}

/// Stream one release asset into `dest`, reporting progress about once per
/// mebibyte instead of on every socket read.
fn fetch_url(
    url: &str,
    label: &str,
    dest: &Path,
    progress: &mut impl FnMut(u64, u64),
) -> Result<(), String> {
    let mut response = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("could not create the HTTP client: {e}"))?
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|e| format!("could not download {label}: {e}"))?;
    let total = response.content_length().unwrap_or(0);
    let mut file = File::create(dest).map_err(|e| format!("could not write the download: {e}"))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut done = 0u64;
    let mut reported = 0u64;
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|e| format!("could not read the download: {e}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|e| format!("could not write the download: {e}"))?;
        done += read as u64;
        if done - reported >= 1024 * 1024 {
            reported = done;
            progress(done, total);
        }
    }
    file.flush()
        .map_err(|e| format!("could not write the download: {e}"))?;
    progress(done, total);
    Ok(())
}

/// Unpack a bundle archive into `root`, refusing entries that would land
/// outside it.
fn unpack(archive: &Path, root: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| format!("could not open the archive: {e}"))?;
    let mut tar = tar::Archive::new(BzDecoder::new(file));
    for entry in tar
        .entries()
        .map_err(|e| format!("could not read the archive: {e}"))?
    {
        let mut entry = entry.map_err(|e| format!("could not read the archive: {e}"))?;
        let unpacked = entry
            .unpack_in(root)
            .map_err(|e| format!("could not extract the archive: {e}"))?;
        if !unpacked {
            return Err("the archive contains a path outside the model cache".to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bundle directory with the files the loader requires.
    fn bundle_tree(root: &Path, name: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tiny-encoder.onnx"), b"encoder").unwrap();
        std::fs::write(dir.join("tiny-decoder.onnx"), b"decoder").unwrap();
        std::fs::write(dir.join("tiny-tokens.txt"), b"tokens").unwrap();
    }

    #[test]
    fn bundles_download_from_the_release_page() {
        for bundle in BUNDLES {
            assert_eq!(
                bundle.url(),
                format!(
                    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/{}.tar.bz2",
                    bundle.dir
                )
            );
        }
    }

    #[test]
    fn vad_asset_uses_the_release_url_and_requires_a_nonempty_file() {
        assert_eq!(
            VAD_URL,
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx"
        );
        let models = tempfile::tempdir().unwrap();
        assert!(!is_vad_installed(models.path()));
        fs::write(models.path().join(VAD_MODEL_FILE), b"").unwrap();
        assert!(!is_vad_installed(models.path()));
        fs::write(models.path().join(VAD_MODEL_FILE), b"model").unwrap();
        assert!(is_vad_installed(models.path()));
    }

    #[test]
    fn unavailable_vad_cache_keeps_a_complete_whisper_install_usable() {
        let models = tempfile::tempdir().unwrap();
        let bundle = &BUNDLES[0];
        bundle_tree(models.path(), bundle.dir);
        let unavailable = models.path().join("vad-cache");
        fs::write(&unavailable, b"blocks directory creation").unwrap();

        let installed = download_with_vad(bundle, models.path(), &unavailable, |_, _| {});
        assert!(bundle.is_installed(models.path()));
        assert_eq!(installed, Ok(models.path().join(bundle.dir)));
    }

    #[test]
    fn invalid_archive_preserves_an_existing_bundle_directory() {
        let models = tempfile::tempdir().unwrap();
        let bundle = &BUNDLES[0];
        let dest = models.path().join(bundle.dir);
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("tokens.txt"), b"existing tokens").unwrap();

        let result = install_bundle(bundle, models.path(), |archive| {
            fs::write(archive, b"invalid archive").unwrap();
            Ok(())
        });

        assert!(result.is_err());
        assert_eq!(
            fs::read(dest.join("tokens.txt")).unwrap(),
            b"existing tokens"
        );
    }

    #[test]
    fn unpack_extracts_a_complete_bundle() {
        let work = tempfile::tempdir().unwrap();
        let source = work.path().join("source");
        bundle_tree(&source, BUNDLES[1].dir);
        let archive = work.path().join("bundle.tar.bz2");
        let encoder = bzip2::write::BzEncoder::new(
            File::create(&archive).unwrap(),
            bzip2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(encoder);
        tar.append_dir_all(BUNDLES[1].dir, source.join(BUNDLES[1].dir))
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let models = work.path().join("models");
        std::fs::create_dir_all(&models).unwrap();
        unpack(&archive, &models).unwrap();
        assert!(BUNDLES[1].is_installed(&models));
        assert!(!BUNDLES[0].is_installed(&models));
    }

    #[test]
    fn unpack_refuses_entries_outside_the_cache() {
        let work = tempfile::tempdir().unwrap();
        let archive = work.path().join("escape.tar.bz2");
        let encoder = bzip2::write::BzEncoder::new(
            File::create(&archive).unwrap(),
            bzip2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        let raw = b"../outside.txt\0";
        header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
        header.set_size(1);
        header.set_cksum();
        tar.append(&header, &b"x"[..]).unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let models = work.path().join("models");
        std::fs::create_dir_all(&models).unwrap();
        assert!(unpack(&archive, &models).is_err());
    }
}
