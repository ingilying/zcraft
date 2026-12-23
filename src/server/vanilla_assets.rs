//! Runtime downloader and ZIP extractor for official Mojang Minecraft `server.jar` data.
//!
//! Avoids redistributing any Mojang copyrighted assets (`.nbt` structures, worldgen JSONs, tags)
//! in the repository. At runtime, ZCraft downloads the official Mojang `server.jar` from
//! `piston-meta.mojang.com`, verifies its SHA-1 checksum, and extracts `data/minecraft/` from
//! `META-INF/versions/<mc_version>/server-<mc_version>.jar` into a local cache directory.

use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha1::{Digest, Sha1};
use thiserror::Error;
use tracing::info;
use zip::ZipArchive;

/// Official Mojang version manifest v2 endpoint.
pub const MOJANG_VERSION_MANIFEST_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Debug, Error)]
pub enum VanillaAssetsError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("HTTP download error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("Minecraft version '{0}' not found in Mojang version manifest")]
    VersionNotFound(String),
    #[error("Mojang version metadata missing server jar download URL")]
    MissingServerDownload,
    #[error(
        "SHA-1 checksum mismatch for downloaded server.jar (expected {expected}, got {actual})"
    )]
    ChecksumMismatch { expected: String, actual: String },
    #[error("bundler server.jar missing inner jar entry '{0}'")]
    MissingInnerJar(String),
    #[error("vanilla data cache missing and automatic download is disabled")]
    DownloadDisabled,
}

#[derive(Debug, Deserialize)]
struct VersionManifest {
    versions: Vec<VersionEntry>,
}

#[derive(Debug, Deserialize)]
struct VersionEntry {
    id: String,
    url: String,
}

#[derive(Debug, Deserialize)]
struct VersionMetadata {
    downloads: VersionDownloads,
}

#[derive(Debug, Deserialize)]
struct VersionDownloads {
    server: Option<DownloadArtifact>,
}

#[derive(Debug, Deserialize)]
struct DownloadArtifact {
    sha1: String,
    url: String,
}

/// Ensures official vanilla `data/` for `mc_version` is extracted under `<cache_dir>/<mc_version>/data`.
///
/// Resolution order:
/// 1. Already extracted on disk (`<cache_dir>/<mc_version>/data/minecraft/worldgen/structure_set`)
/// 2. Local server jar specified by `ZCRAFT_VANILLA_SERVER_JAR` env var (if set and exists)
/// 3. Official Mojang download from `piston-meta.mojang.com` (verified via SHA-1) when `allow_download == true`
pub async fn ensure_vanilla_data(
    cache_dir: impl AsRef<Path>,
    mc_version: &str,
    allow_download: bool,
) -> Result<PathBuf, VanillaAssetsError> {
    let version_dir = cache_dir.as_ref().join(mc_version);
    let data_dir = version_dir.join("data");
    if is_extracted_data_ready(&data_dir) {
        return Ok(data_dir);
    }

    // Check explicit local jar override (useful in offline environments or CI caches)
    if let Ok(env_jar) = std::env::var("ZCRAFT_VANILLA_SERVER_JAR") {
        let jar_path = PathBuf::from(env_jar);
        if jar_path.is_file() {
            info!(jar = %jar_path.display(), "extracting vanilla data from local server.jar");
            extract_data_from_server_jar(&jar_path, mc_version, &version_dir)?;
            return Ok(data_dir);
        }
    }

    let cached_jar = version_dir.join(format!("server-{mc_version}.jar"));
    if !cached_jar.is_file() {
        if !allow_download {
            return Err(VanillaAssetsError::DownloadDisabled);
        }
        download_official_server_jar(mc_version, &cached_jar).await?;
    }

    let jar_for_extract = cached_jar.clone();
    let out_dir = version_dir.clone();
    let ver = mc_version.to_owned();
    tokio::task::spawn_blocking(move || {
        extract_data_from_server_jar(&jar_for_extract, &ver, &out_dir)
    })
    .await
    .map_err(|e| io::Error::other(format!("extract task join error: {e}")))??;

    Ok(data_dir)
}

fn is_extracted_data_ready(data_dir: &Path) -> bool {
    data_dir.join("minecraft/worldgen/structure_set").is_dir()
        && data_dir.join("minecraft/structure").is_dir()
}

/// Downloads the official Mojang `server.jar` for `mc_version` and verifies its SHA-1 checksum.
pub async fn download_official_server_jar(
    mc_version: &str,
    dest_path: impl AsRef<Path>,
) -> Result<(), VanillaAssetsError> {
    let dest = dest_path.as_ref();
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let client = reqwest::Client::builder()
        .user_agent("ZCraft/0.1 (Minecraft Rust Server)")
        .build()?;

    info!(mc = mc_version, "fetching Mojang version manifest");
    let manifest: VersionManifest = client
        .get(MOJANG_VERSION_MANIFEST_URL)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let entry = manifest
        .versions
        .into_iter()
        .find(|v| v.id == mc_version)
        .ok_or_else(|| VanillaAssetsError::VersionNotFound(mc_version.to_owned()))?;

    let meta: VersionMetadata = client
        .get(&entry.url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let artifact = meta
        .downloads
        .server
        .ok_or(VanillaAssetsError::MissingServerDownload)?;

    info!(mc = mc_version, url = %artifact.url, "downloading official Mojang server.jar");
    let bytes = client
        .get(&artifact.url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    let actual_sha1 = hex_lower(&Sha1::digest(&bytes));
    if actual_sha1 != artifact.sha1.to_ascii_lowercase() {
        return Err(VanillaAssetsError::ChecksumMismatch {
            expected: artifact.sha1,
            actual: actual_sha1,
        });
    }

    let tmp = dest.with_extension("jar.tmp");
    fs::write(&tmp, &bytes)?;
    fs::rename(&tmp, dest)?;
    info!(
        mc = mc_version,
        bytes = bytes.len(),
        sha1 = %actual_sha1,
        "downloaded and verified official Mojang server.jar"
    );
    Ok(())
}

/// Extracts `data/minecraft/` (structures, worldgen JSONs, tags, registries) and `version.json`
/// from an official Mojang bundler `server.jar` into `output_dir`.
///
/// Returns the number of extracted files.
pub fn extract_data_from_server_jar(
    jar_path: impl AsRef<Path>,
    mc_version: &str,
    output_dir: impl AsRef<Path>,
) -> Result<usize, VanillaAssetsError> {
    let jar_file = fs::File::open(jar_path.as_ref())?;
    let mut outer = ZipArchive::new(jar_file)?;

    // Official MC 1.18+ server.jar is a bundler wrapping `META-INF/versions/<ver>/server-<ver>.jar`.
    let inner_entry_name = format!("META-INF/versions/{mc_version}/server-{mc_version}.jar");
    let mut inner_bytes = Vec::new();
    let has_inner = match outer.by_name(&inner_entry_name) {
        Ok(mut entry) => {
            entry.read_to_end(&mut inner_bytes)?;
            true
        }
        Err(zip::result::ZipError::FileNotFound) => false,
        Err(e) => return Err(e.into()),
    };

    if has_inner {
        let mut inner = ZipArchive::new(Cursor::new(inner_bytes))?;
        extract_minecraft_data_entries(&mut inner, output_dir.as_ref())
    } else if outer.by_name("version.json").is_ok() {
        // Direct non-bundler server jar
        extract_minecraft_data_entries(&mut outer, output_dir.as_ref())
    } else {
        Err(VanillaAssetsError::MissingInnerJar(inner_entry_name))
    }
}

fn extract_minecraft_data_entries<R: Read + io::Seek>(
    archive: &mut ZipArchive<R>,
    output_dir: &Path,
) -> Result<usize, VanillaAssetsError> {
    fs::create_dir_all(output_dir)?;
    let mut extracted = 0usize;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        if !name.starts_with("data/minecraft/") && name != "version.json" {
            continue;
        }
        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        let out_path = output_dir.join(rel_path);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = fs::File::create(&out_path)?;
        io::copy(&mut entry, &mut out_file)?;
        extracted += 1;
    }

    Ok(extracted)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Zlib-compressed bundle of vanilla MC 26.3 worldgen JSON files emitted by `build.rs`.
const EMBEDDED_WORLDGEN_ZLIB: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_worldgen.zlib"));

/// Materializes the compile-time embedded vanilla worldgen JSON bundle into a deterministic
/// temporary directory so standalone release binaries run the full MC 26.3 3D `DensityFunction`
/// terrain, Jigsaw structures, and 67-biome natural spawner outside the source repository.
pub fn ensure_embedded_worldgen_dir() -> io::Result<PathBuf> {
    use flate2::read::ZlibDecoder;

    // Include a content fingerprint so updated binaries never reuse a stale extraction cache.
    let mut fingerprint = 0xcbf29ce484222325u64;
    for &b in EMBEDDED_WORLDGEN_ZLIB {
        fingerprint ^= u64::from(b);
        fingerprint = fingerprint.wrapping_mul(0x100000001b3);
    }
    let base_dir = std::env::temp_dir().join(format!(
        "zcraft-worldgen-{}-{}-{fingerprint:016x}",
        crate::core::MC_VERSION,
        crate::core::WORLD_VERSION
    ));
    let marker = base_dir.join(".ready");
    if marker.is_file() {
        return Ok(base_dir);
    }

    fs::create_dir_all(&base_dir)?;
    let mut decoder = ZlibDecoder::new(EMBEDDED_WORLDGEN_ZLIB);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw)?;

    let mut pos = 0usize;
    let read_u32 = |buf: &[u8], idx: &mut usize| -> io::Result<usize> {
        let end = *idx + 4;
        if end > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated embedded worldgen archive",
            ));
        }
        let val = u32::from_le_bytes(buf[*idx..end].try_into().unwrap()) as usize;
        *idx = end;
        Ok(val)
    };

    let count = read_u32(&raw, &mut pos)?;
    for _ in 0..count {
        let path_len = read_u32(&raw, &mut pos)?;
        if pos + path_len > raw.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated embedded worldgen path",
            ));
        }
        let rel = std::str::from_utf8(&raw[pos..pos + path_len])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        pos += path_len;

        let content_len = read_u32(&raw, &mut pos)?;
        if pos + content_len > raw.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated embedded worldgen file",
            ));
        }
        let content = &raw[pos..pos + content_len];
        pos += content_len;

        let out_path = base_dir.join(rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&out_path, content)?;
    }

    fs::write(&marker, b"ok")?;
    Ok(base_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MC_VERSION;
    use uuid::Uuid;

    #[test]
    fn embedded_worldgen_pack_includes_features_and_structure_sets() {
        let out_dir = ensure_embedded_worldgen_dir().expect("extract embedded worldgen pack");
        for rel in [
            "minecraft/worldgen/feature/oak.json",
            "minecraft/worldgen/placed_feature/ore_iron_middle.json",
            "minecraft/worldgen/block_state_provider/flower_plain.json",
            "minecraft/worldgen/structure_set/villages.json",
            "minecraft/worldgen/structure/bastion_remnant.json",
            "minecraft/worldgen/biome/plains.json",
        ] {
            assert!(out_dir.join(rel).is_file(), "missing embedded {rel}");
        }
    }

    #[test]
    fn extracts_official_data_from_bundler_server_jar_if_present() {
        let jar = Path::new(
            "Paper/paper-server/.gradle/caches/paperweight/taskCache/downloadServerJar.jar",
        );
        if !jar.exists() {
            return;
        }
        let out_dir =
            std::env::temp_dir().join(format!("zcraft_jar_extract_{}", Uuid::new_v4().simple()));
        let count = extract_data_from_server_jar(jar, MC_VERSION, &out_dir).unwrap();
        assert!(
            count > 1000,
            "expected >1000 vanilla data files, got {count}"
        );
        assert!(
            out_dir
                .join("data/minecraft/worldgen/structure_set/villages.json")
                .is_file()
        );
        assert!(
            out_dir
                .join("data/minecraft/structure/pillager_outpost/watchtower.nbt")
                .is_file()
        );
        let _ = fs::remove_dir_all(&out_dir);
    }
}
