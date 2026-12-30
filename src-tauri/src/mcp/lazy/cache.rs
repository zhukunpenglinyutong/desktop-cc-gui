use super::{list_methods, Cache, CacheStore};
use std::path::PathBuf;
use std::time::Duration;

const CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(super) struct FileStore {
    pub(super) dir: PathBuf,
    pub(super) command: Vec<String>,
    pub(super) cwd: String,
}

impl FileStore {
    fn path(&self, protocol_version: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let mut parts = self.command.clone();
        parts.push(self.cwd.clone());
        parts.push(protocol_version.to_string());
        let digest = Sha256::digest(parts.join("\0").as_bytes());
        self.dir.join(format!("{digest:x}.json"))
    }
}

impl CacheStore for FileStore {
    fn load(&self, protocol_version: &str) -> Option<Cache> {
        let path = self.path(protocol_version);
        let age = std::fs::metadata(&path)
            .ok()?
            .modified()
            .ok()?
            .elapsed()
            .ok()?;
        if age > CACHE_MAX_AGE {
            return None;
        }
        let cache: Cache = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        let complete = list_methods(&cache.initialize)
            .into_iter()
            .all(|method| cache.lists.contains_key(method));
        (cache.initialize.is_object() && complete).then_some(cache)
    }

    fn save(&self, protocol_version: &str, cache: &Cache) {
        let path = self.path(protocol_version);
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&self.dir)?;
            let bytes = serde_json::to_vec(cache).map_err(std::io::Error::other)?;
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::write(&temp, bytes)?;
            std::fs::rename(&temp, &path)
        };
        if let Err(error) = write() {
            eprintln!("[mcp-lazy] cache write failed: {error}");
        }
    }
}
