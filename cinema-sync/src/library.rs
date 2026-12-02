use crate::config::Config;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Selection {
    pub root: usize,
    #[serde(default)]
    pub path: PathBuf,
}
impl Selection {
    pub async fn resolve(&self, config: &Config, movie: bool) -> Result<PathBuf> {
        let root = config
            .movie_dirs
            .get(self.root)
            .ok_or_else(|| anyhow::anyhow!("Unknown movie folder"))?;
        ensure!(
            self.path
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
            "Path must stay within the selected folder"
        );
        let root = tokio::fs::canonicalize(root).await?;
        let result = tokio::fs::canonicalize(root.join(&self.path)).await?;
        ensure!(result.starts_with(root), "Path leaves the selected folder");
        let meta = tokio::fs::metadata(&result).await?;
        if movie {
            ensure!(
                meta.is_file() && is_movie(&result),
                "Select a supported movie file"
            );
        } else {
            ensure!(meta.is_dir(), "Select a directory");
        }
        Ok(result)
    }
}
pub fn is_movie(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mkv"
                    | "mp4"
                    | "m4v"
                    | "mov"
                    | "avi"
                    | "ts"
                    | "mts"
                    | "m2ts"
                    | "mpeg"
                    | "mpg"
                    | "webm"
            )
        })
}

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub selection: Selection,
    pub directory: bool,
    pub bytes: u64,
    pub absolute: Option<PathBuf>,
    pub track: crate::track::Status,
}
pub async fn browse(config: &Config, selection: &Selection, search: &str) -> Result<Vec<Entry>> {
    let dir = selection.resolve(config, false).await?;
    let mut entries = tokio::fs::read_dir(dir).await?;
    let mut list = Vec::new();
    let search = search.to_lowercase();
    while let Some(entry) = entries.next_entry().await? {
        let kind = entry.file_type().await?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let next = Selection {
            root: selection.root,
            path: selection.path.join(entry.file_name()),
        };
        if kind.is_dir() {
            list.push(Entry {
                name,
                selection: next,
                directory: true,
                bytes: 0,
                absolute: None,
                track: crate::track::Status::default(),
            });
        } else if kind.is_file() && name.to_lowercase().contains(&search) && is_movie(&entry.path())
        {
            let bytes = entry.metadata().await?.len();
            let track = crate::track::status(config, &entry.path()).await;
            list.push(Entry {
                name,
                selection: next,
                directory: false,
                bytes,
                absolute: Some(entry.path()),
                track,
            });
        }
    }
    list.sort_unstable_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(list)
}

pub async fn map_plex(path: &str, config: &Config) -> Result<PathBuf> {
    let path = path.replace('\\', "/");
    let mut mappings: Vec<_> = config.plex.mappings.iter().collect();
    mappings.sort_by_key(|m| std::cmp::Reverse(m.plex.len()));
    let mut candidate = PathBuf::from(&path);
    for mapping in mappings {
        let prefix = mapping.plex.replace('\\', "/");
        let prefix = prefix.trim_end_matches('/');
        if let Some(tail) = path.strip_prefix(prefix).and_then(|s| s.strip_prefix('/')) {
            ensure!(
                tail.split('/').all(|s| s != ".." && s != "."),
                "Invalid Plex file path"
            );
            candidate = mapping.local.join(tail);
            break;
        }
    }
    let found = tokio::fs::canonicalize(candidate).await?;
    for root in &config.movie_dirs {
        if let Ok(root) = tokio::fs::canonicalize(root).await
            && found.starts_with(root)
        {
            ensure!(
                is_movie(&found) && tokio::fs::metadata(&found).await?.is_file(),
                "Plex file is not a movie"
            );
            return Ok(found);
        }
    }
    anyhow::bail!("Plex file is outside the configured movie folders")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PathMapping;
    use tokio::fs;

    #[tokio::test]
    async fn maps_exact_movies_and_rejects_paths_outside_selected_roots() -> Result<()> {
        let base = std::env::temp_dir().join(format!("cinema-sync-library-{}", std::process::id()));
        let first = base.join("first");
        let second = base.join("alternate");
        let outside = base.join("outside");
        for folder in [&first, &second, &outside] {
            fs::create_dir_all(folder).await?;
            fs::write(folder.join("The Movie.mkv"), []).await?;
        }
        let result = async {
            let mut config = Config {
                movie_dirs: vec![first.clone(), second.clone()],
                ..Default::default()
            };
            config.plex.mappings = vec![
                PathMapping {
                    plex: "/media".into(),
                    local: first.clone(),
                },
                PathMapping {
                    plex: "/media/restored".into(),
                    local: second.clone(),
                },
                PathMapping {
                    plex: "/unshared".into(),
                    local: outside,
                },
            ];
            let first_movie = first.join("The Movie.mkv").canonicalize()?;
            let second_movie = second.join("The Movie.mkv").canonicalize()?;
            assert_eq!(
                map_plex("/media/The Movie.mkv", &config).await?,
                first_movie
            );
            assert_eq!(
                map_plex("/media/restored/The Movie.mkv", &config).await?,
                second_movie
            );
            assert!(map_plex("/unshared/The Movie.mkv", &config).await.is_err());
            assert!(map_plex("/media/missing.mkv", &config).await.is_err());
            let invalid = Selection {
                root: 0,
                path: "../alternate/The Movie.mkv".into(),
            };
            assert!(invalid.resolve(&config, true).await.is_err());
            Ok(())
        }
        .await;
        fs::remove_dir_all(base).await?;
        result
    }
}
