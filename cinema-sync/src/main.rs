mod config;
mod fire_tv;
mod jobs;
mod library;
mod live;
mod media;
mod picture;
mod playback;
mod plex;
mod preview;
mod stream;
mod track;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use config::{Config, Processing};
use playback::{Command, Player};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Notify, RwLock};

#[derive(Clone)]
struct App {
    config: Arc<RwLock<Config>>,
    config_file: PathBuf,
    save: Arc<Mutex<()>>,
    track_changes: Arc<Mutex<()>>,
    queue: jobs::Queue,
    player: Player,
    client: reqwest::Client,
    wake: Arc<Notify>,
}
struct Failure(anyhow::Error);
impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":format!("{:#}",self.0)})),
        )
            .into_response()
    }
}
type Api<T> = std::result::Result<Json<T>, Failure>;

#[tokio::main]
async fn main() -> Result<()> {
    let path = std::env::var_os("CINEMA_SYNC_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| "config.json".into());
    let config = Config::load(&path).await?;
    config.validate()?;
    let listen = std::env::var("CINEMA_SYNC_LISTEN")
        .ok()
        .map(|address| address.parse::<std::net::SocketAddr>())
        .transpose()
        .context("Invalid CINEMA_SYNC_LISTEN address")?
        .unwrap_or(config.listen);
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("Could not listen on {listen}"))?;
    let address = listener.local_addr()?;
    let config = Arc::new(RwLock::new(config));
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;
    let player = Player::new(config.clone(), client.clone());
    let wake = Arc::new(Notify::new());
    let plex_socket_healthy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(plex::poll(
        config.clone(),
        client.clone(),
        player.clone(),
        wake.clone(),
        plex_socket_healthy.clone(),
    ));
    tokio::spawn(plex::listen(
        config.clone(),
        wake.clone(),
        plex_socket_healthy,
    ));
    let app = App {
        config,
        config_file: path,
        save: Arc::new(Mutex::new(())),
        track_changes: Arc::new(Mutex::new(())),
        player: player.clone(),
        client,
        wake,
        queue: jobs::Queue::default(),
    };
    let routes = Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../web/index.html")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/app.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/app.css"),
                )
            }),
        )
        .route("/api/config", get(config_get).post(config_set))
        .route("/api/features", get(features))
        .route("/api/browse", post(browse))
        .route("/api/movie", post(movie))
        .route("/api/preview", post(preview))
        .route("/api/jobs", get(jobs).post(add_jobs))
        .route("/api/jobs/{id}/cancel", post(cancel))
        .route("/api/jobs/{id}/retry", post(retry))
        .route("/api/track/delete", post(delete_track))
        .route("/api/tracks", get(list_tracks))
        .route("/api/tracks/{id}/delete", post(delete_indexed_track))
        .route("/api/controller/test", post(controller))
        .route("/api/plex/clients", post(clients))
        .route(
            "/api/plex/webhook",
            post(webhook).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/api/fire-tv/timing",
            post(fire_tv_timing).layer(DefaultBodyLimit::max(2048)),
        )
        .route("/api/playing", get(playing).post(play))
        .with_state(app);
    println!("RustRGB Cinema Sync is listening on {address}");
    axum::serve(
        listener,
        routes.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            match signal(SignalKind::terminate()) {
                Ok(mut terminate) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {},
                        _ = terminate.recv() => {},
                    }
                }
                Err(_) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        let (done, restored) = tokio::sync::oneshot::channel();
        if player.send(Command::Shutdown(done)).await.is_ok() {
            let _ = restored.await;
        }
    })
    .await?;
    Ok(())
}
async fn fire_tv_timing(
    State(app): State<App>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(sample): Json<fire_tv::Sample>,
) -> StatusCode {
    let command = Command::FireTv(
        peer.ip().to_canonical(),
        tokio::time::Instant::now(),
        sample,
    );
    if app.player.command.try_send(command).is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}
async fn config_get(State(app): State<App>) -> Api<Config> {
    let mut config = app.config.read().await.clone();
    config.plex.token.clear();
    Ok(Json(config))
}
async fn config_set(State(app): State<App>, Json(mut next): Json<Config>) -> Api<Value> {
    next.validate()?;
    let _save = app.save.lock().await;
    let previous = app.config.read().await.clone();
    if next.plex.token.is_empty() {
        next.plex.token = previous.plex.token;
    }
    if let Some(dir) = app
        .config_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(dir).await?;
    }
    let temporary = track::Temporary(app.config_file.with_extension("json.tmp"));
    {
        use tokio::io::AsyncWriteExt;
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut output = options.open(&temporary.0).await?;
        output.write_all(&serde_json::to_vec_pretty(&next)?).await?;
        output.flush().await?;
    }
    track::replace_file(&temporary.0, &app.config_file).await?;
    app.queue.dispatch(Some(next.concurrency));
    let restart = next.listen != previous.listen;
    *app.config.write().await = next;
    app.player.send(Command::Configured).await?;
    app.wake.notify_one();
    Ok(Json(json!({"saved":true,"restart_listener":restart})))
}
async fn features(State(app): State<App>) -> Api<media::Features> {
    let config = app.config.read().await.clone();
    Ok(Json(media::Features::detect(&config).await?))
}
#[derive(Deserialize)]
struct Browse {
    #[serde(flatten)]
    selection: library::Selection,
    #[serde(default)]
    search: String,
}
async fn browse(State(app): State<App>, Json(query): Json<Browse>) -> Api<Vec<library::Entry>> {
    let config = app.config.read().await.clone();
    Ok(Json(
        library::browse(&config, &query.selection, &query.search).await?,
    ))
}
async fn movie(State(app): State<App>, Json(selection): Json<library::Selection>) -> Api<Value> {
    let config = app.config.read().await.clone();
    let path = selection.resolve(&config, true).await?;
    Ok(Json(
        json!({"info":media::probe(&config,&path).await?,"track":track::status(&config,&path).await}),
    ))
}
#[derive(Deserialize)]
struct Preview {
    selection: library::Selection,
    seconds: f64,
    settings: Option<Processing>,
}
async fn preview(State(app): State<App>, Json(request): Json<Preview>) -> Api<preview::Preview> {
    let mut config = app.config.read().await.clone();
    if let Some(settings) = request.settings {
        settings.validate()?;
        config.processing = settings;
    }
    let path = request.selection.resolve(&config, true).await?;
    Ok(Json(
        preview::inspect(&config, &path, request.seconds).await?,
    ))
}
async fn jobs(State(app): State<App>) -> Json<Vec<jobs::Job>> {
    Json(app.queue.list())
}
#[derive(Deserialize)]
struct Batch {
    files: Vec<library::Selection>,
    settings: Option<Processing>,
}
async fn add_jobs(State(app): State<App>, Json(batch): Json<Batch>) -> Api<Vec<u64>> {
    let mut config = app.config.read().await.clone();
    if let Some(settings) = batch.settings {
        settings.validate()?;
        config.processing = settings;
    }
    let mut paths = vec![];
    for item in batch.files {
        paths.push(item.resolve(&config, true).await?);
    }
    let _guard = app.track_changes.lock().await;
    Ok(Json(app.queue.add(config, paths)))
}
async fn cancel(State(app): State<App>, Path(id): Path<u64>) -> Api<Value> {
    Ok(Json(json!({"canceled":app.queue.cancel(id)})))
}
async fn retry(State(app): State<App>, Path(id): Path<u64>) -> Api<Vec<u64>> {
    let config = app.config.read().await.clone();
    let _guard = app.track_changes.lock().await;
    Ok(Json(
        app.queue
            .retry(id, config)
            .ok_or_else(|| anyhow::anyhow!("Job cannot be retried"))?,
    ))
}
async fn delete_track(
    State(app): State<App>,
    Json(selection): Json<library::Selection>,
) -> Api<Value> {
    let config = app.config.read().await.clone();
    let path = selection.resolve(&config, true).await?;
    remove_saved_track(&app, &config, &path).await
}

async fn list_tracks(State(app): State<App>) -> Api<Vec<track::LibraryTrack>> {
    let config = app.config.read().await.clone();
    Ok(Json(track::list(&config).await?))
}

async fn delete_indexed_track(State(app): State<App>, Path(id): Path<String>) -> Api<Value> {
    let config = app.config.read().await.clone();
    let track = track::indexed(&config, &id).await?;
    remove_saved_track(&app, &config, &track.source).await
}

async fn remove_saved_track(app: &App, config: &Config, path: &std::path::Path) -> Api<Value> {
    let _guard = app.track_changes.lock().await;
    if app.queue.busy(path) {
        return Err(anyhow::anyhow!("Wait for processing to finish").into());
    }
    let playing = app.player.status.read().await;
    if playing.available
        && playing.streaming
        && path
            .file_name()
            .is_some_and(|file| file == playing.filename.as_str())
    {
        return Err(anyhow::anyhow!("Stop playback before deleting its saved track").into());
    }
    drop(playing);
    track::delete(config, path).await?;
    Ok(Json(json!({"deleted":true})))
}
async fn controller(
    State(app): State<App>,
    Json(settings): Json<config::Controller>,
) -> Api<stream::ControllerStatus> {
    Ok(Json(stream::discover(&app.client, &settings).await?))
}
async fn clients(
    State(app): State<App>,
    Json(mut settings): Json<config::Plex>,
) -> Api<Vec<plex::Device>> {
    if settings.token.is_empty() {
        settings.token = app.config.read().await.plex.token.clone();
    }
    Ok(Json(plex::devices(&app.client, &settings).await?))
}
async fn webhook(State(app): State<App>, mut multipart: Multipart) -> Result<StatusCode, Failure> {
    while let Some(field) = multipart.next_field().await? {
        if field.name() == Some("payload") {
            let payload = serde_json::from_slice(&field.bytes().await?)?;
            if plex::event_wakes(&payload, &app.config.read().await.plex.client) {
                app.wake.notify_one();
            }
            return Ok(StatusCode::NO_CONTENT);
        }
    }
    Err(anyhow::anyhow!("Plex webhook payload is missing").into())
}
async fn playing(State(app): State<App>) -> Json<playback::Status> {
    Json(app.player.status.read().await.clone())
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Play {
    Start { selection: library::Selection },
    Pause,
    Resume,
    Stop,
    Seek { seconds: f64 },
    Test { pattern: String },
}
async fn play(State(app): State<App>, Json(request): Json<Play>) -> Api<Value> {
    let command = match request {
        Play::Start { selection } => {
            let config = app.config.read().await.clone();
            Command::Start(selection.resolve(&config, true).await?)
        }
        Play::Pause => Command::Pause,
        Play::Resume => Command::Resume,
        Play::Stop => Command::Stop,
        Play::Seek { seconds } => playback::checked_seek(seconds)?,
        Play::Test { pattern } => {
            (|| -> Result<()> {
                ensure!(
                    [
                        "red", "green", "blue", "white", "full", "moving", "top", "right",
                        "bottom", "left", "edges"
                    ]
                    .contains(&pattern.as_str()),
                    "Unknown test pattern"
                );
                Ok(())
            })()?;
            Command::Test(pattern)
        }
    };
    app.player.send(command).await?;
    Ok(Json(json!({"accepted":true})))
}
