use crate::{
    config::Config,
    track::{self, Progress},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Processing,
    Completed,
    Failed,
    Canceled,
}
#[derive(Clone, Serialize)]
pub struct Job {
    pub id: u64,
    pub movie: PathBuf,
    pub state: State,
    pub progress: Option<Progress>,
    pub error: Option<String>,
}
struct Task {
    job: Job,
    config: Config,
    cancel: Option<oneshot::Sender<()>>,
}
#[derive(Default)]
struct Inner {
    tasks: BTreeMap<u64, Task>,
    next: u64,
    concurrency: usize,
}
#[derive(Clone, Default)]
pub struct Queue(Arc<Mutex<Inner>>);
impl Queue {
    pub fn list(&self) -> Vec<Job> {
        self.0
            .lock()
            .unwrap()
            .tasks
            .values()
            .map(|t| t.job.clone())
            .collect()
    }
    pub fn busy(&self, path: &std::path::Path) -> bool {
        self.0.lock().unwrap().tasks.values().any(|t| {
            t.job.movie == path && matches!(t.job.state, State::Queued | State::Processing)
        })
    }
    pub fn add(&self, config: Config, paths: Vec<PathBuf>) -> Vec<u64> {
        let mut inner = self.0.lock().unwrap();
        let mut ids = vec![];
        for movie in paths {
            if inner.tasks.values().any(|t| {
                t.job.movie == movie && matches!(t.job.state, State::Queued | State::Processing)
            }) {
                continue;
            }
            inner.next += 1;
            let id = inner.next;
            let job = Job {
                id,
                movie,
                state: State::Queued,
                progress: None,
                error: None,
            };
            inner.tasks.insert(
                id,
                Task {
                    job,
                    config: config.clone(),
                    cancel: None,
                },
            );
            ids.push(id);
        }
        drop(inner);
        self.dispatch(Some(config.concurrency));
        ids
    }
    pub fn cancel(&self, id: u64) -> bool {
        let mut inner = self.0.lock().unwrap();
        let Some(task) = inner.tasks.get_mut(&id) else {
            return false;
        };
        if task.job.state == State::Queued {
            task.job.state = State::Canceled;
            return true;
        }
        task.cancel
            .take()
            .is_some_and(|cancel| cancel.send(()).is_ok())
    }
    pub fn retry(&self, id: u64, config: Config) -> Option<Vec<u64>> {
        let movie = {
            let inner = self.0.lock().unwrap();
            let task = inner.tasks.get(&id)?;
            if !matches!(task.job.state, State::Failed | State::Canceled) {
                return None;
            }
            task.job.movie.clone()
        };
        Some(self.add(config, vec![movie]))
    }
    pub fn dispatch(&self, concurrency: Option<usize>) {
        let mut inner = self.0.lock().unwrap();
        if let Some(concurrency) = concurrency {
            inner.concurrency = concurrency;
        }
        let concurrency = inner.concurrency;
        let running = inner
            .tasks
            .values()
            .filter(|t| t.job.state == State::Processing)
            .count();
        for task in inner
            .tasks
            .values_mut()
            .filter(|t| t.job.state == State::Queued)
            .take(concurrency.saturating_sub(running))
        {
            let (cancel, stop) = oneshot::channel();
            task.job.state = State::Processing;
            task.cancel = Some(cancel);
            let id = task.job.id;
            let path = task.job.movie.clone();
            let config = task.config.clone();
            let queue = self.clone();
            tokio::spawn(async move {
                let process = track::prepare(&config, &path, |p| {
                    if let Some(task) = queue.0.lock().unwrap().tasks.get_mut(&id) {
                        task.job.progress = Some(p);
                    }
                });
                let result = tokio::select! { biased; _=stop=>None, result=process=>Some(result) };
                // Publishing the two-file track cannot be canceled midway.
                queue.0.lock().unwrap().tasks.get_mut(&id).unwrap().cancel = None;
                let result = match result {
                    Some(Ok(track)) => Some(track.publish().await),
                    Some(Err(error)) => Some(Err(error)),
                    None => None,
                };
                {
                    let mut inner = queue.0.lock().unwrap();
                    let task = inner.tasks.get_mut(&id).unwrap();
                    task.job.state = match result {
                        Some(Ok(_)) => {
                            if let Some(progress) = task.job.progress.as_mut() {
                                progress.stage = "Ready".into();
                                progress.percent = 100.0;
                                progress.remaining_seconds = None;
                            }
                            State::Completed
                        }
                        Some(Err(e)) => {
                            task.job.error = Some(format!("{e:#}"));
                            State::Failed
                        }
                        None => State::Canceled,
                    };
                }
                queue.dispatch(None);
            });
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::{fs, time};

    #[tokio::test]
    async fn cancel_queued_and_running_jobs() -> Result<()> {
        let temp = track::Temporary(
            std::env::temp_dir().join(format!("cinema-sync-queue-test-{}", std::process::id())),
        );
        fs::write(&temp.0, "#!/bin/sh\nexec sleep 20\n").await?;
        fs::set_permissions(&temp.0, std::fs::Permissions::from_mode(0o700)).await?;
        let config = Config {
            ffprobe: temp.0.clone(),
            ..Default::default()
        };
        let queue = Queue::default();
        let ids = queue.add(config, vec!["one.mkv".into(), "two.mkv".into()]);
        assert!(queue.cancel(ids[1]));
        time::timeout(Duration::from_secs(2), async {
            while queue.list()[0].progress.is_none() {
                time::sleep(Duration::from_millis(5)).await;
            }
            assert!(queue.cancel(ids[0]));
            while queue.list()[0].state != State::Canceled {
                time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        assert!(queue.list().iter().all(|job| job.state == State::Canceled));
        Ok(())
    }
}
