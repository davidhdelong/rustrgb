use crate::{
    config::{Config, Plex},
    library,
    playback::{Command, Mode, Observation, Player},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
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
        fire_tv_address: if session["Player"]["product"] == "Plex for Amazon FireTV" {
            session["Player"]["address"]
                .as_str()
                .and_then(|address| address.parse().ok())
        } else {
            None
        },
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
fn playback_notification(message: &str, selected: &str) -> bool {
    if selected.is_empty() {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(message) else {
        return false;
    };
    let notification = &value["NotificationContainer"];
    array(&notification["PlaySessionStateNotification"])
        .iter()
        .any(|event| event["clientIdentifier"] == selected)
}

pub async fn listen(config: Arc<RwLock<Config>>, wake: Arc<Notify>, healthy: Arc<AtomicBool>) {
    loop {
        let settings = config.read().await.plex.clone();
        if !settings.client.is_empty()
            && let Ok(mut address) = url(&settings, ":/websockets/notifications")
            && address.set_scheme("ws").is_ok()
        {
            use tokio_tungstenite::tungstenite::client::IntoClientRequest;
            if let Ok(mut request) = address.as_str().into_client_request() {
                if !settings.token.is_empty()
                    && let Ok(mut token) = settings.token.parse::<reqwest::header::HeaderValue>()
                {
                    token.set_sensitive(true);
                    request.headers_mut().insert("X-Plex-Token", token);
                }
                listen_connection(request, &settings, &config, &wake, &healthy).await;
                if healthy.swap(false, Ordering::Relaxed) {
                    wake.notify_one();
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn listen_connection(
    request: impl tokio_tungstenite::tungstenite::client::IntoClientRequest + Unpin,
    settings: &Plex,
    config: &RwLock<Config>,
    wake: &Notify,
    healthy: &AtomicBool,
) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let Ok(Ok((mut socket, _))) = tokio::time::timeout(
        Duration::from_secs(3),
        tokio_tungstenite::connect_async(request),
    )
    .await
    else {
        return;
    };
    let mut last_response = Instant::now();
    let mut check = tokio::time::interval(Duration::from_secs(3));
    loop {
        tokio::select! {
            message = socket.next() => {
                match message {
                    Some(Ok(Message::Text(message))) => {
                        if playback_notification(&message, &settings.client) {
                            wake.notify_one();
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_response = Instant::now();
                        if !healthy.swap(true, Ordering::Relaxed) {
                            wake.notify_one();
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
            _ = check.tick() => {
                let current = config.read().await.plex.clone();
                if current.url != settings.url || current.token != settings.token || current.client != settings.client {
                    break;
                }
                if last_response.elapsed() > Duration::from_secs(8)
                    || !matches!(tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Ping(Default::default()))).await, Ok(Ok(())))
                {
                    break;
                }
            }
        }
    }
}

pub async fn poll(
    config: Arc<RwLock<Config>>,
    client: reqwest::Client,
    player: Player,
    wake: Arc<Notify>,
    healthy: Arc<AtomicBool>,
) {
    loop {
        let config = config.read().await.clone();
        let mut seconds = config.plex.idle_poll_seconds;
        if !config.plex.url.is_empty() && !config.plex.client.is_empty() {
            let next = match current(&client, &config).await {
                Ok(value) => {
                    if value.is_some() {
                        seconds = if healthy.load(Ordering::Relaxed) {
                            1.0
                        } else {
                            0.25
                        };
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
    #[tokio::test]
    async fn websocket_playback_event_wakes_the_poller() -> Result<()> {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{accept_async, tungstenite::Message};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (send_event, send_when_ready) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await?;
            let mut socket = accept_async(stream).await?;
            let Some(Ok(Message::Ping(payload))) = socket.next().await else {
                anyhow::bail!("Expected a WebSocket heartbeat");
            };
            socket.send(Message::Pong(payload)).await?;
            send_when_ready.await?;
            let event = json!({"NotificationContainer":{"PlaySessionStateNotification":[
                {"clientIdentifier":"tv","state":"paused","viewOffset":61768}
            ]}});
            socket.send(Message::Text(event.to_string().into())).await?;
            Ok::<_, anyhow::Error>(())
        });
        let config = Arc::new(RwLock::new(Config {
            plex: Plex {
                url: format!("http://{address}"),
                client: "tv".into(),
                ..Default::default()
            },
            ..Default::default()
        }));
        let wake = Arc::new(Notify::new());
        let healthy = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(listen(config, wake.clone(), healthy.clone()));
        tokio::time::timeout(Duration::from_secs(3), wake.notified()).await?;
        assert!(healthy.load(Ordering::Relaxed));
        send_event.send(()).unwrap();
        let received = tokio::time::timeout(Duration::from_secs(3), wake.notified()).await;
        task.abort();
        received?;
        server.await??;
        Ok(())
    }

    #[test]
    fn playback_events_wake_only_the_selected_client() {
        let event = json!({"NotificationContainer":{"PlaySessionStateNotification":[
            {"clientIdentifier":"tv","state":"paused","viewOffset":61768}
        ]}})
        .to_string();
        assert!(playback_notification(&event, "tv"));
        assert!(!playback_notification(&event, "other"));
        assert!(!playback_notification("invalid", "tv"));
    }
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
