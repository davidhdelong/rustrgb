use crate::{
    config::{Config, Plex},
    library,
    playback::{Command, Mode, Observation, Player},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, RwLock},
    time::Instant,
};

#[derive(Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}
fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn marked(value: &Value) -> bool {
    value.as_bool() == Some(true) || value.as_i64() == Some(1) || value.as_str() == Some("1")
}
fn id(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|v| v.to_string()))
}
fn milliseconds(value: &Value) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(0.0)
        / 1000.0
}

fn url(settings: &Plex, path: &str) -> Result<reqwest::Url> {
    let mut base = reqwest::Url::parse(&settings.url).context("Enter the Plex Media Server URL")?;
    ensure!(
        base.scheme() == "http"
            && base.has_host()
            && base.username().is_empty()
            && base.password().is_none(),
        "Enter the local Plex server HTTP URL"
    );
    let prefix = base.path().trim_end_matches('/').to_owned();
    base.set_path(&format!("{prefix}/{path}"));
    base.set_query(None);
    base.set_fragment(None);
    Ok(base)
}
async fn fetch(client: &reqwest::Client, settings: &Plex, path: &str) -> Result<Value> {
    let mut request = client
        .get(url(settings, path)?)
        .header("Accept", "application/json");
    if !settings.token.is_empty() {
        request = request.header("X-Plex-Token", &settings.token);
    }
    Ok(request.send().await?.error_for_status()?.json().await?)
}
pub async fn devices(client: &reqwest::Client, settings: &Plex) -> Result<Vec<Device>> {
    let sessions = fetch(client, settings, "status/sessions").await?;
    let mut known = BTreeMap::new();
    for session in array(&sessions["MediaContainer"]["Metadata"]) {
        let player = &session["Player"];
        if let Some(id) = id(&player["machineIdentifier"]) {
            known.insert(
                id,
                player["title"].as_str().unwrap_or("Plex player").to_owned(),
            );
        }
    }
    if let Ok(clients) = fetch(client, settings, "clients").await {
        for player in array(&clients["MediaContainer"]["Server"]) {
            if let Some(id) = id(&player["machineIdentifier"]) {
                known.insert(
                    id,
                    player["name"].as_str().unwrap_or("Plex player").to_owned(),
                );
            }
        }
    }
    Ok(known
        .into_iter()
        .map(|(id, name)| Device { id, name })
        .collect())
}
fn selected(items: &[Value]) -> Result<Option<&Value>> {
    if items.len() < 2 {
        return Ok(items.first());
    }
    let mut candidates = items.iter().filter(|item| marked(&item["selected"]));
    let first = candidates.next();
    anyhow::ensure!(
        first.is_some() && candidates.next().is_none(),
        "Plex did not identify the active media version or part"
    );
    Ok(first)
}
fn source(session: &Value) -> Result<Option<&str>> {
    let Some(media) = selected(array(&session["Media"]))? else {
        return Ok(None);
    };
    let Some(part) = selected(array(&media["Part"]))? else {
        return Ok(None);
    };
    Ok(part["file"].as_str())
}

async fn current(client: &reqwest::Client, config: &Config) -> Result<Option<Observation>> {
    let requested = Instant::now();
    let sessions = fetch(client, &config.plex, "status/sessions").await?;
    let observed = requested + requested.elapsed() / 2;
    let mut matches = array(&sessions["MediaContainer"]["Metadata"])
        .iter()
        .filter(|s| s["type"] == "movie" && s["Player"]["machineIdentifier"] == config.plex.client);
    let Some(session) = matches.next() else {
        return Ok(None);
    };
    ensure!(
        matches.next().is_none(),
        "Plex reported multiple movies for the selected device"
    );
    let mode = match session["Player"]["state"].as_str().unwrap_or("playing") {
        "paused" => Mode::Paused,
        "buffering" => Mode::Buffering,
        "stopped" => return Ok(None),
        _ => Mode::Playing,
    };
    let locate = async {
        let mut path = source(session)?.map(str::to_owned);
        if path.is_none() {
            let key = id(&session["ratingKey"]).context("Plex did not identify the movie")?;
            ensure!(
                !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()),
                "Invalid Plex rating key"
            );
            let data = fetch(client, &config.plex, &format!("library/metadata/{key}")).await?;
            let item = array(&data["MediaContainer"]["Metadata"])
                .first()
                .context("Plex movie metadata is missing")?;
            path = source(item)?.map(str::to_owned);
        }
        let path = path.context("Plex did not report the actual media file")?;
        let filename = path
            .replace('\\', "/")
            .rsplit('/')
            .next()
            .unwrap_or(&path)
            .to_owned();
        match library::map_plex(&path, config).await {
            Ok(local) => Ok((filename, Some(local), None)),
            Err(error) => Ok((
                filename,
                None,
                Some(format!("Could not map the Plex file: {error:#}")),
            )),
        }
    };
    let (filename, path, issue) = match locate.await {
        Ok(values) => values,
        Err(error) => (String::new(), None, Some(format!("{error:#}"))),
    };
    Ok(Some(Observation {
        title: session["title"].as_str().unwrap_or("Plex movie").into(),
        filename,
        path,
        issue,
        device: session["Player"]["title"]
            .as_str()
            .unwrap_or(&config.plex.client)
            .into(),
        position: milliseconds(&session["viewOffset"]),
        duration: milliseconds(&session["duration"]),
        mode,
        observed,
    }))
}

pub fn event_wakes(payload: &Value, selected: &str) -> bool {
    !selected.is_empty()
        && matches!(
            payload["event"].as_str(),
            Some("media.play" | "media.pause" | "media.resume" | "media.stop")
        )
        && payload["Player"]["uuid"] == selected
}
pub async fn poll(
    config: Arc<RwLock<Config>>,
    client: reqwest::Client,
    player: Player,
    wake: Arc<Notify>,
) {
    loop {
        let config = config.read().await.clone();
        let mut seconds = config.plex.idle_poll_seconds;
        if !config.plex.url.is_empty() && !config.plex.client.is_empty() {
            let next = match current(&client, &config).await {
                Ok(value) => {
                    if value.is_some() {
                        seconds = 0.25;
                    }
                    Command::Plex(value)
                }
                Err(e) => {
                    if player.status.read().await.streaming {
                        seconds = 1.0;
                    }
                    Command::PlexError(format!("Plex connection: {e:#}"))
                }
            };
            if player.send(next).await.is_err() {
                break;
            }
        } else if !player.status.read().await.owner.is_empty() {
            let _ = player.send(Command::Plex(None)).await;
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_secs_f32(seconds))=>{},_=wake.notified()=>{}}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn refuses_ambiguous_versions_and_wakes_only_target_device() {
        let s = json!({"Media":[{"Part":[{"file":"/movies/cut1.mkv"}]},{"Part":[{"file":"/movies/cut2.mkv"}]}]});
        assert!(source(&s).is_err());
        let s = json!({"Media":[{"selected":1,"Part":[{"file":"/movies/cut1.mkv"}]},{"Part":[{"file":"/movies/cut2.mkv"}]}]});
        assert_eq!(source(&s).unwrap(), Some("/movies/cut1.mkv"));
        let hook = json!({"event":"media.pause","Player":{"uuid":"tv"}});
        assert!(event_wakes(&hook, "tv") && event_wakes(&hook, "tv")); // An event only wakes polling.
        assert!(!event_wakes(&hook, "tablet"));
    }
}
