//! Portable geometric calibration with explicit capture-mode identity.
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::calibration::{Mesh, Point};

pub const MAX_PROFILE_BYTES: usize = 524_288;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaptureIdentity {
    pub backend: String,
    pub device: Option<String>,
    pub size: [u32; 2],
    pub encoding: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub version: u32,
    pub name: String,
    pub capture: CaptureIdentity,
    pub grid: [usize; 2],
    pub observations: Vec<Option<Point>>,
}

impl Profile {
    pub fn mesh(&self) -> Result<Mesh, &'static str> {
        if self.version != 1
            || self.name.trim().is_empty()
            || self.name.len() > 80
            || self.name.chars().any(char::is_control)
            || !self.grid.into_iter().all(|side| (2..=65).contains(&side))
            || !self
                .capture
                .size
                .into_iter()
                .all(|side| (1..=4096).contains(&side))
            || !matches!(
                (
                    &*self.capture.backend,
                    &*self.capture.encoding,
                    &self.capture.device
                ),
                ("synthetic", "linear_rgb", None)
                    | ("v4l2", "mjpeg" | "yuyv", Some(_))
                    | ("file", "mjpeg", Some(_))
            )
            || self.capture.device.as_deref().is_some_and(|path| {
                (self.capture.backend == "v4l2" && !path.starts_with("/dev/"))
                    || path.is_empty()
                    || path.len() > 512
                    || path.chars().any(char::is_control)
            })
        {
            return Err("invalid profile metadata");
        }
        let mesh = Mesh::new(
            self.grid[0],
            self.grid[1],
            self.capture.size,
            &self.observations,
            0.05,
        )?;
        if mesh.coverage().folded_triangles != 0 {
            return Err("calibration mesh folds over itself");
        }
        Ok(mesh)
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let mut contents = Vec::new();
        File::open(path)?
            .take((MAX_PROFILE_BYTES + 1) as u64)
            .read_to_end(&mut contents)?;
        if contents.len() > MAX_PROFILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "calibration profile is too large",
            ));
        }
        serde_json::from_slice(&contents)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

/// A development or deployment state directory chosen by the operator.
#[derive(Clone)]
pub struct Store {
    directory: std::path::PathBuf,
}

#[derive(Serialize)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub capture: CaptureIdentity,
}

impl Store {
    pub fn new(directory: std::path::PathBuf) -> Self {
        Self { directory }
    }

    fn path(&self, id: &str) -> io::Result<std::path::PathBuf> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid profile ID",
            ));
        }
        Ok(self.directory.join(format!("{id}.json")))
    }

    pub fn save(&self, profile: &Profile) -> io::Result<String> {
        profile
            .mesh()
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        if self.list()?.len() >= 128 {
            return Err(io::Error::other("profile storage limit reached"));
        }
        let id = random_id()?;
        let path = self.path(&id)?;
        self.write(&path, &serde_json::to_vec(profile)?)?;
        Ok(id)
    }

    pub fn read(&self, id: &str) -> io::Result<Profile> {
        Profile::read(&self.path(id)?)
    }

    pub fn list(&self) -> io::Result<Vec<Entry>> {
        let directory = match std::fs::read_dir(&self.directory) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut profiles = Vec::new();
        for file in directory {
            let file = file?;
            if !file.file_type()?.is_file() {
                continue;
            }
            let file_name = file.file_name();
            let Some(id) = file_name
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            if let Ok(profile) = self.read(id) {
                profiles.push(Entry {
                    id: id.to_owned(),
                    name: profile.name,
                    capture: profile.capture,
                });
            }
        }
        profiles.sort_unstable_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Ok(profiles)
    }

    pub fn select(&self, id: &str) -> io::Result<()> {
        self.path(id)?;
        self.write(&self.directory.join("active"), id.as_bytes())
    }

    pub fn active(&self) -> io::Result<Option<Profile>> {
        let mut id = String::new();
        match File::open(self.directory.join("active")) {
            Ok(file) => {
                file.take(33).read_to_string(&mut id)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        self.read(&id).map(Some)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(&self.directory)?;
        let temporary = self.directory.join(format!(".{}.tmp", random_id()?));
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, path)?;
            File::open(&self.directory)?.sync_all()
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_reopens_a_valid_named_profile() {
        let directory = std::env::temp_dir().join(format!("vision-test-{}", random_id().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(directory.clone());
        let store = Store::new(directory.clone());
        assert!(store.list().unwrap().is_empty());
        assert!(store.active().unwrap().is_none());
        assert!(!directory.exists());
        let profile = Profile {
            version: 1,
            name: "Living room".into(),
            capture: CaptureIdentity {
                backend: "synthetic".into(),
                device: None,
                size: [64, 48],
                encoding: "linear_rgb".into(),
            },
            grid: [2, 2],
            observations: [(0., 0.), (63., 0.), (0., 47.), (63., 47.)]
                .map(|(x, y)| Some(Point { x, y }))
                .to_vec(),
        };
        let id = store.save(&profile).unwrap();
        assert_eq!(store.list().unwrap()[0].id, id);
        store.select(&id).unwrap();
        let reopened = Store::new(directory);
        let selected = reopened.active().unwrap().unwrap();
        assert_eq!(selected.capture, profile.capture);
        assert_eq!(selected.name, profile.name);
        assert_eq!(selected.observations, profile.observations);
        assert!(reopened.read("../active").is_err());
    }
}
