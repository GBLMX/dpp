use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use dpp_core::{SourceConfig, StaticIndex, StaticIndexPackage, cache_dir, sha512_bytes};
use dpp_modrinth::default_user_agent;
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

const STATIC_INDEX_TTL_SECS: u64 = 300;

#[derive(Debug, Serialize, Deserialize)]
struct CachedStaticIndex {
    fetched_at: u64,
    packages: Vec<StaticIndexPackage>,
}

pub(crate) fn static_index_cache_path(url: &str) -> PathBuf {
    let key = sha512_bytes(url.as_bytes());
    cache_dir()
        .join("metadata")
        .join(format!("static-{key}.json"))
}

pub(crate) fn fetch_static_index(source: &SourceConfig, offline: bool) -> Result<StaticIndex> {
    let url = source
        .url
        .as_deref()
        .with_context(|| format!("static source {} has no URL", source.name))?;
    let cache_path = static_index_cache_path(url);

    match read_cache(&cache_path) {
        Ok(Some((fetched_at, index))) => {
            let fresh = now_unix().saturating_sub(fetched_at) <= STATIC_INDEX_TTL_SECS;
            if offline || fresh {
                return Ok(index);
            }
        }
        Err(error) if offline => {
            return Err(error).with_context(|| {
                format!(
                    "offline mode: failed to read static source {} cache {}",
                    source.name,
                    cache_path.display()
                )
            });
        }
        Ok(None) | Err(_) => {}
    }

    if offline {
        bail!(
            "offline mode: static source {} index is not cached ({})",
            source.name,
            cache_path.display()
        );
    }

    let text = fetch_text(url)
        .with_context(|| format!("failed to fetch static source {} from {url}", source.name))?;
    let mut index = StaticIndex::from_json_str(&text)
        .with_context(|| format!("invalid static source {} index", source.name))?;
    resolve_package_urls(&mut index, url)
        .with_context(|| format!("failed to resolve URLs for static source {}", source.name))?;
    index
        .validate()
        .with_context(|| format!("invalid static source {} index", source.name))?;
    let _ = write_cache(&cache_path, &index);
    Ok(index)
}

fn read_cache(path: &Path) -> Result<Option<(u64, StaticIndex)>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let cached: CachedStaticIndex = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to decode {}", path.display()))?;
    let index = StaticIndex {
        packages: cached.packages,
    };
    index
        .validate()
        .with_context(|| format!("invalid cached static index {}", path.display()))?;
    Ok(Some((cached.fetched_at, index)))
}

fn write_cache(path: &Path, index: &StaticIndex) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create cache directory {}", parent.display()))?;
    let cached = CachedStaticIndex {
        fetched_at: now_unix(),
        packages: index.packages.clone(),
    };
    let bytes = serde_json::to_vec(&cached).context("failed to encode static source cache")?;
    let mut temporary = NamedTempFile::new_in(parent).with_context(|| {
        format!(
            "failed to create temporary cache file in {}",
            parent.display()
        )
    })?;
    temporary
        .write_all(&bytes)
        .with_context(|| format!("failed to write {}", path.display()))?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("failed to persist {}", path.display()))?;
    Ok(())
}

fn fetch_text(url: &str) -> Result<String> {
    if let Some(path) = file_url_path(url) {
        return fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()));
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("static source URL must start with https://, http://, or file://");
    }

    let mut headers = HeaderMap::new();
    let user_agent = default_user_agent();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(&user_agent).context("invalid static source User-Agent")?,
    );
    let client = Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(30))
        .build()
        .context("failed to build static source HTTP client")?;
    let response = client
        .get(url)
        .send()
        .with_context(|| format!("request to {url} failed"))?;
    let status = response.status();
    let body = response
        .text()
        .with_context(|| format!("failed to read response from {url}"))?;
    if !status.is_success() {
        bail!("static source returned HTTP {status} for {url}: {body}");
    }
    Ok(body)
}

fn resolve_package_urls(index: &mut StaticIndex, base_url: &str) -> Result<()> {
    if base_url.starts_with("file://") {
        let base_path = file_url_path(base_url)
            .with_context(|| format!("invalid file URL for static source: {base_url}"))?;
        let parent = base_path
            .parent()
            .with_context(|| format!("static source URL has no parent: {base_url}"))?;
        for package in &mut index.packages {
            if is_absolute_url(&package.url) {
                continue;
            }
            let path = parent.join(&package.url);
            package.url = Url::from_file_path(&path)
                .map_err(|()| anyhow::anyhow!("failed to convert {} to file URL", path.display()))?
                .to_string();
        }
        return Ok(());
    }

    let base =
        Url::parse(base_url).with_context(|| format!("invalid static source URL: {base_url}"))?;
    for package in &mut index.packages {
        if is_absolute_url(&package.url) {
            continue;
        }
        package.url = base
            .join(&package.url)
            .with_context(|| format!("failed to resolve package URL {}", package.url))?
            .to_string();
    }
    Ok(())
}

fn is_absolute_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://")
}

pub(crate) fn file_url_path(url: &str) -> Option<PathBuf> {
    if !url.starts_with("file://") {
        return None;
    }
    Url::parse(url).ok()?.to_file_path().ok()
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;
    use dpp_core::SourceType;

    #[test]
    fn fetches_and_caches_static_index_over_http() {
        let body = serde_json::to_string(&vec![StaticIndexPackage {
            id: "local:demo".to_owned(),
            version: "1.0.0".to_owned(),
            url: "pack.zip".to_owned(),
            sha512: "a".repeat(128),
            size: 1,
            mc_versions: Vec::new(),
            min_format: Some(serde_json::json!([121, 0])),
            max_format: Some(serde_json::json!([121, 0])),
            pack_format: None,
            supported_formats: None,
            dependencies: Default::default(),
            conflicts: Default::default(),
            host: Default::default(),
            load_weight: 20,
            yanked: false,
            published_at: None,
        }])
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
        });
        let url = format!("http://{address}/index.json");
        let cache_path = static_index_cache_path(&url);
        let _ = fs::remove_file(&cache_path);
        let source = SourceConfig::new("private", SourceType::Static, Some(url), 10, true);
        let index = fetch_static_index(&source, false).unwrap();
        server.join().unwrap();
        assert_eq!(index.packages.len(), 1);
        assert_eq!(index.packages[0].url, format!("http://{address}/pack.zip"));
        let cached = fetch_static_index(&source, true).unwrap();
        assert_eq!(cached.packages[0].url, index.packages[0].url);
        let _ = fs::remove_file(cache_path);
    }
}
