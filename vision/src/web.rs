use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response, Sse, sse::Event},
    routing::{get, post},
};
use futures_util::stream;
use serde_json::Value;

use crate::{
    bars::Settings as BarSettings,
    color::{Color, Regional},
    config::{Config, MAX_CONFIG_BYTES},
    diagnostics::{Log, ResourcesMonitor},
    display::{DisplayGeometry, DisplaySession, secret_matches},
    flicker::Meter,
    marker::{MeasurementSettings, Session, Target},
    profile::{CaptureIdentity, MAX_PROFILE_BYTES, Profile, Store},
    regional::{GRID, Measurements, Sampler},
    runtime::{AdaptiveSampling, CalibrationUpdate, ColorControl, LedIdentification, Snapshots},
    sampling::{SamplingMap, Zone},
    scan::{Action as ScanAction, GridScan, Plan as ScanPlan},
};

#[derive(Clone)]
pub struct AppState {
    pub snapshots: Snapshots,
    pub identification: LedIdentification,
    pub shutdown: Arc<AtomicBool>,
    pub mode: Value,
    pub startup_config: Value,
    pub calibration: Session,
    pub display: DisplaySession,
    pub scan: GridScan,
    pub calibration_key: Option<Arc<str>>,
    pub profiles: Option<ProfileState>,
    pub color: ColorControl,
    pub diagnostics: Log,
    pub flicker: Meter,
    pub camera_controls: Arc<tokio::sync::Mutex<()>>,
    pub resources: ResourcesMonitor,
    pub color_profiles: Arc<BTreeMap<String, Color>>,
}

#[derive(Clone)]
pub struct ProfileState {
    store: Arc<Mutex<Store>>,
    capture: CaptureIdentity,
    layout: Arc<Vec<Zone>>,
    depths: [f32; 2],
    density: [usize; 2],
    bars: BarSettings,
    update: CalibrationUpdate,
}

impl ProfileState {
    pub fn new(
        store: Store,
        capture: CaptureIdentity,
        layout: Vec<Zone>,
        depths: [f32; 2],
        density: [usize; 2],
        bars: BarSettings,
        update: CalibrationUpdate,
    ) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            capture,
            layout: Arc::new(layout),
            depths,
            density,
            bars,
            update,
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../web/index.html")) }),
        )
        .route(
            "/patterns",
            get(|| async { Html(include_str!("../web/patterns.html")) }),
        )
        .route(
            "/app.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../web/app.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/patterns.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/patterns.js"),
                )
            }),
        )
        .route(
            "/calibration",
            get(|| async { Html(include_str!("../web/calibration.html")) }),
        )
        .route(
            "/calibration.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/calibration.js"),
                )
            }),
        )
        .route(
            "/calibration/display",
            get(|| async { Html(include_str!("../web/display.html")) }),
        )
        .route(
            "/display.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/display.js"),
                )
            }),
        )
        .route(
            "/calibration/calibration.mp4",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "video/mp4"),
                        (
                            header::CONTENT_DISPOSITION,
                            "attachment; filename=vision-calibration.mp4",
                        ),
                    ],
                    include_bytes!("../assets/calibration.mp4").as_slice(),
                )
            }),
        )
        .route(
            "/api/v1/calibration/scan",
            get(scan_status)
                .post(control_scan)
                .layer(DefaultBodyLimit::max(MAX_PROFILE_BYTES)),
        )
        .route("/api/v1/calibration/display/socket", get(display_socket))
        .route("/api/v1/calibration/display/pair", post(pair_display))
        .route("/api/v1/calibration/display/status", get(display_status))
        .route(
            "/api/v1/calibration/validate",
            post(validate_profile).layer(DefaultBodyLimit::max(MAX_PROFILE_BYTES)),
        )
        .route(
            "/api/v1/calibration/pattern",
            get(pattern)
                .post(issue_pattern)
                .delete(cancel_pattern)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/calibration/display/measurement",
            post(configure_display).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/calibration/pattern/{id}/validate",
            post(validate_display_pattern).layer(DefaultBodyLimit::max(MAX_PROFILE_BYTES)),
        )
        .route(
            "/api/v1/calibration/pattern/{id}/result",
            get(pattern_result),
        )
        .route(
            "/api/v1/calibration/profiles",
            get(list_profiles)
                .post(save_profile)
                .layer(DefaultBodyLimit::max(MAX_PROFILE_BYTES)),
        )
        .route(
            "/api/v1/calibration/regional/patch",
            post(regional_patch).layer(DefaultBodyLimit::max(MAX_PROFILE_BYTES)),
        )
        .route(
            "/api/v1/calibration/regional/patch/{id}",
            get(regional_result),
        )
        .route(
            "/api/v1/calibration/regional/fit",
            post(regional_fit).layer(DefaultBodyLimit::max(MAX_PROFILE_BYTES)),
        )
        .route("/api/v1/calibration/profiles/{id}", get(read_profile))
        .route(
            "/api/v1/calibration/profiles/{id}/activate",
            post(activate_profile).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/camera",
            get(|| async { Html(include_str!("../web/camera.html")) }),
        )
        .route(
            "/camera.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/camera.js"),
                )
            }),
        )
        .merge(camera_routes())
        .route(
            "/color",
            get(|| async { Html(include_str!("../web/color.html")) }),
        )
        .route(
            "/color.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/color.js"),
                )
            }),
        )
        .route(
            "/api/v1/color",
            get(read_color)
                .put(write_color)
                .layer(DefaultBodyLimit::max(262_144)),
        )
        .route("/api/v1/color/profiles", get(color_profiles))
        .route(
            "/api/v1/color/regional",
            axum::routing::put(write_regional).layer(DefaultBodyLimit::max(262_144)),
        )
        .route(
            "/layout",
            get(|| async { Html(include_str!("../web/layout.html")) }),
        )
        .route(
            "/layout.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/layout.js"),
                )
            }),
        )
        .route("/api/v1/layout/{index}/pixels", get(sample_pixels))
        .route("/api/v1/layout/{index}/identify", post(identify_led))
        .route(
            "/api/v1/layout/identify",
            axum::routing::delete(cancel_identification),
        )
        .route(
            "/diagnostics",
            get(|| async { Html(include_str!("../web/diagnostics.html")) }),
        )
        .route(
            "/diagnostics.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/diagnostics.js"),
                )
            }),
        )
        .route("/api/v1/resources", get(resources))
        .route("/api/v1/diagnostics", get(diagnostic_report))
        .route(
            "/api/v1/camera/flicker",
            get(flicker_result)
                .post(start_flicker)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/settings",
            get(|| async { Html(include_str!("../web/settings.html")) }),
        )
        .route(
            "/settings.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/settings.js"),
                )
            }),
        )
        .route("/api/v1/config", get(backup_config))
        .route(
            "/api/v1/config/validate",
            post(validate_config).layer(DefaultBodyLimit::max(MAX_CONFIG_BYTES)),
        )
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/readyz", get(ready))
        .route("/api/v1/status", get(status))
        .route("/api/v1/mode", get(mode))
        .route("/api/v1/preview.bmp", get(preview))
        .route("/api/v1/events", get(events))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            authorize_calibration,
        ))
        .layer(middleware::from_fn(response_headers))
        .with_state(state)
}

async fn authorize_calibration(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if path.starts_with("/api/v1/calibration/")
        && (!request.method().is_safe()
            || path.ends_with("/display/status")
            || path.ends_with("/scan"))
        && path != "/api/v1/calibration/validate"
        && path != "/api/v1/calibration/regional/fit"
    {
        let authorized = state.calibration_key.as_deref().is_some_and(|key| {
            request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .is_some_and(|value| secret_matches(key, value))
        });
        if !authorized {
            return pattern_error(
                StatusCode::UNAUTHORIZED,
                "a calibration administrator key is required",
            );
        }
    }
    next.run(request).await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanCommand {
    action: ScanAction,
    grid: Option<[usize; 2]>,
    profile: Option<Profile>,
    color: Option<bool>,
}

async fn scan_status(State(state): State<AppState>) -> Json<crate::scan::Status> {
    Json(state.scan.status())
}

async fn control_scan(State(state): State<AppState>, Json(request): Json<ScanCommand>) -> Response {
    let color = request.color.unwrap_or(false);
    let plan = match (request.grid, request.profile, color) {
        (Some(_), Some(_), _) | (_, None, true) => {
            return pattern_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "choose a grid or a geometry profile for the requested calibration scan",
            );
        }
        (Some(grid), None, false) => Some(ScanPlan::Grid(grid)),
        (None, Some(profile), _) => {
            if serde_json::to_value(&profile.capture).ok().as_ref() != state.mode.get("capture") {
                return pattern_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "profile does not match the running camera mode",
                );
            }
            match tokio::task::spawn_blocking(move || {
                let mesh = profile.mesh()?;
                if color {
                    Ok(ScanPlan::Color(Arc::new(Sampler::new(&mesh, GRID)?)))
                } else {
                    Ok(ScanPlan::GrayCode(Arc::new(mesh)))
                }
            })
            .await
            {
                Ok(Ok(plan)) => Some(plan),
                Ok(Err(error)) => return pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
        (None, None, false) => None,
    };
    match state.scan.control(
        request.action,
        plan,
        state.calibration,
        state.display,
        state.snapshots,
        state.shutdown,
    ) {
        Ok(status) => Json(status).into_response(),
        Err(error) => pattern_error(StatusCode::CONFLICT, error),
    }
}

async fn pair_display(State(state): State<AppState>) -> Response {
    match state.display.offer(Instant::now()) {
        Ok(code) => {
            state.calibration.cancel();
            Json(serde_json::json!({"code": code, "expires_seconds": 120})).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn display_status(State(state): State<AppState>) -> Json<Value> {
    let geometry = state.display.dimensions();
    Json(serde_json::json!({
        "paired": state.display.paired(),
        "dimensions": geometry.map(|value| value.canvas),
        "screen_dimensions": geometry.map(|value| value.screen),
        "fills_screen": geometry.map(DisplayGeometry::fills_screen),
    }))
}

async fn display_socket(State(state): State<AppState>, socket: WebSocketUpgrade) -> Response {
    socket
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |socket| follow_display(state, socket))
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum DisplayMessage {
    Pair {
        code: String,
    },
    Acknowledge {
        id: u32,
        dimensions: [u32; 2],
        screen: [u32; 2],
    },
}

async fn follow_display(state: AppState, mut socket: WebSocket) {
    let Ok(Some(Ok(Message::Text(text)))) =
        tokio::time::timeout(Duration::from_secs(5), socket.recv()).await
    else {
        return;
    };
    let Ok(DisplayMessage::Pair { code }) = serde_json::from_str(&text) else {
        return;
    };
    let Some(generation) = state.display.claim(&code, Instant::now()) else {
        send_display_message(
            &mut socket,
            Message::Text(r#"{"type":"invalid_code"}"#.into()),
        )
        .await;
        return;
    };
    if send_display_message(&mut socket, Message::Text(r#"{"type":"paired"}"#.into())).await {
        let mut heartbeat = tokio::time::interval(Duration::from_secs(2));
        let mut last_pong = Instant::now();
        let mut ping_id = 0u64;
        let mut expected_pong = None;
        let mut interval = tokio::time::interval(Duration::from_millis(60));
        let mut displayed = None;
        let mut initialized = false;
        while !state.shutdown.load(Ordering::Relaxed) && state.display.current(generation) {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if last_pong.elapsed() >= Duration::from_secs(6) {
                        break;
                    }
                    ping_id = ping_id.wrapping_add(1);
                    let packet = ping_id.to_be_bytes();
                    if !send_display_message(&mut socket, Message::Ping(packet.to_vec().into())).await {
                        break;
                    }
                    expected_pong = Some(packet);
                }
                _ = interval.tick() => {
                    let command = state.calibration.command(Instant::now());
                    let id = command.map(|command| command.id);
                    if initialized && id == displayed {
                        continue;
                    }
                    let data = serde_json::json!({"type":"pattern", "command": command});
                    if !send_display_message(&mut socket, Message::Text(data.to_string().into())).await {
                        break;
                    }
                    initialized = true;
                    displayed = id;
                }
                message = socket.recv() => {
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(DisplayMessage::Acknowledge { id, dimensions, screen }) =
                                serde_json::from_str(&text)
                                && displayed == Some(id)
                            {
                                state.display.acknowledge(generation, id, DisplayGeometry { canvas: dimensions, screen }, || {
                                    state.calibration.acknowledge(id, Instant::now());
                                });
                            }
                        }
                        Some(Ok(Message::Pong(payload))) => {
                            if expected_pong.is_some_and(|packet| packet.as_slice() == payload.as_ref()) {
                                last_pong = Instant::now();
                                expected_pong = None;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
            }
        }
    }
    state
        .display
        .disconnect(generation, || state.calibration.cancel());
}

async fn send_display_message(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(2), socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn response_headers(request: axum::extract::Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let valid_host = host.is_none_or(|host| host.parse::<axum::http::uri::Authority>().is_ok());
    let valid_origin = request.headers().get(header::ORIGIN).is_none_or(|origin| {
        host.is_some_and(|host| {
            ["http://", "https://"].into_iter().any(|scheme| {
                origin.as_bytes().strip_prefix(scheme.as_bytes()) == Some(host.as_bytes())
            })
        })
    });
    let websocket = request.uri().path() == "/api/v1/calibration/display/socket";
    if !valid_host || ((!request.method().is_safe() || websocket) && !valid_origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

async fn identify_led(State(state): State<AppState>, Path(index): Path<usize>) -> StatusCode {
    if !state.snapshots.read().live || state.calibration.command(Instant::now()).is_some() {
        return StatusCode::CONFLICT;
    }
    if state.identification.start(index) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn cancel_identification(State(state): State<AppState>) -> StatusCode {
    state.identification.cancel();
    StatusCode::NO_CONTENT
}

async fn ready(State(state): State<AppState>) -> StatusCode {
    if state.snapshots.read().live {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn status(State(state): State<AppState>) -> Result<Json<Value>, StatusCode> {
    serde_json::to_value(&*state.snapshots.read())
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn mode(State(state): State<AppState>) -> Json<Value> {
    let mut mode = state.mode;
    if let Some(name) = &state.snapshots.read().profile_name {
        mode["profile_name"] = serde_json::json!(name);
        mode["calibrated"] = serde_json::json!(true);
    }
    Json(mode)
}

async fn preview(State(state): State<AppState>) -> Response {
    match state.snapshots.read().preview.clone() {
        Some(bytes) => (
            [(header::CONTENT_TYPE, "image/bmp")],
            Body::from(axum::body::Bytes::from_owner(bytes)),
        )
            .into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn events(State(state): State<AppState>) -> impl IntoResponse {
    Sse::new(stream::unfold(state, |state| async move {
        if state.shutdown.load(Ordering::Relaxed) {
            return None;
        }
        let snapshot = state.snapshots.read();
        let event = Event::default()
            .event("status")
            .json_data(&*snapshot)
            .ok()?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        Some((Ok::<_, Infallible>(event), state))
    }))
}

async fn validate_profile(
    State(state): State<AppState>,
    Json(profile): Json<Profile>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mismatch = || {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "Profile does not match the running camera mode"
            })),
        )
    };
    let identity = serde_json::to_value(&profile.capture).map_err(|_| mismatch())?;
    if state.mode.get("capture") != Some(&identity) {
        return Err(mismatch());
    }
    #[derive(serde::Deserialize)]
    struct SamplingGeometry {
        led_layout: Vec<Zone>,
        sampling_depths: [f32; 2],
        sampling_density: [usize; 2],
    }

    let sampling: SamplingGeometry = serde_json::from_value(state.mode).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":"Running layout is unavailable"})),
        )
    })?;
    let result = tokio::task::spawn_blocking(move || {
        let mesh = profile.mesh()?;
        let map = SamplingMap::new(
            &mesh, profile.capture.size, &sampling.led_layout, sampling.sampling_depths,
            sampling.sampling_density,
        )?;
        let enabled = map.zones().iter().filter(|zone| zone.enabled).count();
        let invisible = map.zones().iter()
            .filter(|zone| zone.enabled && zone.offsets.is_empty()).count();
        let partial = map.zones().iter()
            .filter(|zone| zone.enabled && !zone.offsets.is_empty() && zone.missing > 0).count();
        let min_distinct = sampling.sampling_density.into_iter().product::<usize>().min(4);
        let low_resolution: Vec<_> = map.zones().iter().enumerate()
            .filter(|(_, zone)| {
                if !zone.enabled || zone.missing != 0 {
                    return false;
                }
                let mut distinct = Vec::with_capacity(min_distinct);
                for &offset in &zone.offsets {
                    if !distinct.contains(&offset) {
                        distinct.push(offset);
                        if distinct.len() == min_distinct {
                            return false;
                        }
                    }
                }
                true
            })
            .map(|(index, _)| index)
            .collect();
        Ok::<_, &'static str>(Json(serde_json::json!({
            "coverage": mesh.coverage(),
            "suspect_points": crate::calibration::interpolation_outliers(profile.grid, &profile.observations),
            "led_coverage": {"enabled":enabled, "invisible":invisible, "partial":partial, "low_resolution":low_resolution},
        })))
    }).await;
    match result {
        Ok(Ok(report)) => Ok(report),
        Ok(Err(error)) => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": error })),
        )),
        Err(_) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Calibration validation worker failed" })),
        )),
    }
}

async fn pattern(State(state): State<AppState>) -> Json<Value> {
    Json(serde_json::json!(state.calibration.command(Instant::now())))
}

async fn issue_pattern(State(state): State<AppState>, Json(target): Json<Target>) -> Response {
    match state
        .scan
        .while_idle(|| state.calibration.issue(target, Instant::now()))
    {
        Some(Ok(command)) => Json(serde_json::json!(command)).into_response(),
        Some(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        None => pattern_error(StatusCode::CONFLICT, "a grid scan is active"),
    }
}

async fn cancel_pattern(State(state): State<AppState>) -> StatusCode {
    if state
        .scan
        .while_idle(|| state.calibration.cancel())
        .is_none()
    {
        return StatusCode::CONFLICT;
    }
    StatusCode::NO_CONTENT
}

async fn configure_display(
    State(state): State<AppState>,
    Json(settings): Json<MeasurementSettings>,
) -> Response {
    match state
        .scan
        .while_idle(|| state.calibration.configure(settings))
    {
        Some(true) => StatusCode::NO_CONTENT.into_response(),
        Some(false) => pattern_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "choose 100–3000 ms settling and 1–12 frames",
        ),
        None => pattern_error(StatusCode::CONFLICT, "a grid scan is active"),
    }
}

async fn validate_display_pattern(
    State(state): State<AppState>,
    Path(id): Path<u32>,
    Json(profile): Json<Profile>,
) -> Response {
    if serde_json::to_value(&profile.capture).ok().as_ref() != state.mode.get("capture") {
        return pattern_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "profile does not match the running camera mode",
        );
    }
    let session = state.calibration;
    match tokio::task::spawn_blocking(move || {
        let mesh = profile.mesh()?;
        session.validate_pattern(id, Instant::now(), &mesh)
    })
    .await
    {
        Ok(Ok(Some(result))) => Json(result).into_response(),
        Ok(Ok(None)) => StatusCode::ACCEPTED.into_response(),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn pattern_result(State(state): State<AppState>, Path(id): Path<u32>) -> Response {
    let session = state.calibration;
    match tokio::task::spawn_blocking(move || session.result(id, Instant::now())).await {
        Ok(Ok(None)) => StatusCode::ACCEPTED.into_response(),
        Ok(Ok(Some(point))) => Json(serde_json::json!({ "observation": point })).into_response(),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn pattern_error(status: StatusCode, error: &str) -> Response {
    (status, Json(serde_json::json!({ "error": error }))).into_response()
}

async fn with_profile_store(
    state: AppState,
    operation: impl FnOnce(&ProfileState) -> Result<Value, (StatusCode, &'static str)> + Send + 'static,
) -> Response {
    let Some(profiles) = state.profiles else {
        return pattern_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "configure profile_directory to store profiles",
        );
    };
    match tokio::task::spawn_blocking(move || operation(&profiles)).await {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err((status, error))) => pattern_error(status, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

const STORE_ERROR: (StatusCode, &str) =
    (StatusCode::INTERNAL_SERVER_ERROR, "profile storage failed");
const NOT_FOUND: (StatusCode, &str) = (StatusCode::NOT_FOUND, "profile could not be read");
const WRONG_CAMERA: (StatusCode, &str) = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "profile does not match the running camera mode",
);

async fn list_profiles(State(state): State<AppState>) -> Response {
    with_profile_store(state, |profiles| {
        let entries = profiles
            .store
            .lock()
            .unwrap()
            .list()
            .map_err(|_| STORE_ERROR)?;
        Ok(serde_json::json!(entries))
    })
    .await
}

async fn save_profile(State(state): State<AppState>, Json(profile): Json<Profile>) -> Response {
    with_profile_store(state, move |profiles| {
        if profile.capture != profiles.capture {
            return Err(WRONG_CAMERA);
        }
        profile
            .mesh()
            .map_err(|error| (StatusCode::UNPROCESSABLE_ENTITY, error))?;
        let id = profiles
            .store
            .lock()
            .unwrap()
            .save(&profile)
            .map_err(|_| STORE_ERROR)?;
        Ok(serde_json::json!({ "id": id }))
    })
    .await
}

async fn read_profile(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    with_profile_store(state, move |profiles| {
        let profile = profiles
            .store
            .lock()
            .unwrap()
            .read(&id)
            .map_err(|_| NOT_FOUND)?;
        Ok(serde_json::json!(profile))
    })
    .await
}

async fn activate_profile(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(()): Json<()>,
) -> Response {
    with_profile_store(state, move |profiles| {
        let store = profiles.store.lock().unwrap();
        let profile = store.read(&id).map_err(|_| NOT_FOUND)?;
        if profile.capture != profiles.capture {
            return Err(WRONG_CAMERA);
        }
        let invalid = |message| (StatusCode::UNPROCESSABLE_ENTITY, message);
        let mesh = profile.mesh().map_err(invalid)?;
        let update = profiles
            .update
            .prepare(
                AdaptiveSampling {
                    mesh: Arc::new(mesh),
                    layout: (*profiles.layout).clone(),
                    depths: profiles.depths,
                    density: profiles.density,
                    settings: profiles.bars,
                },
                profile.name.clone(),
            )
            .map_err(invalid)?;
        store.select(&id).map_err(|_| STORE_ERROR)?;
        profiles.update.publish(update);
        Ok(serde_json::json!({ "name": profile.name }))
    })
    .await
}

#[cfg(target_os = "linux")]
fn camera_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cameras", get(discover_cameras))
        .route(
            "/api/v1/cameras/{index}/capabilities",
            get(camera_capabilities),
        )
        .route("/api/v1/camera/lock-color", post(lock_camera_color))
        .route(
            "/api/v1/cameras/{index}/capture-config",
            post(camera_capture_config).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/camera/controls/{id}",
            post(write_camera_control).layer(DefaultBodyLimit::max(1024)),
        )
}

#[cfg(not(target_os = "linux"))]
fn camera_routes() -> Router<AppState> {
    Router::new()
}

#[cfg(target_os = "linux")]
async fn discover_cameras() -> Response {
    match tokio::task::spawn_blocking(crate::capabilities::discover).await {
        Ok(Ok(cameras)) => Json(cameras).into_response(),
        _ => pattern_error(StatusCode::SERVICE_UNAVAILABLE, "camera discovery failed"),
    }
}

#[cfg(target_os = "linux")]
async fn camera_capabilities(Path(index): Path<u32>) -> Response {
    let path = std::path::PathBuf::from(format!("/dev/video{index}"));
    match tokio::task::spawn_blocking(move || crate::capabilities::capabilities(&path)).await {
        Ok(Ok(capabilities)) => Json(capabilities).into_response(),
        _ => pattern_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "camera is unavailable or cannot be queried",
        ),
    }
}

#[cfg(target_os = "linux")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureSelection {
    size: [u32; 2],
    fps: u16,
    encoding: crate::config::PixelFormat,
}

#[cfg(target_os = "linux")]
async fn camera_capture_config(
    State(state): State<AppState>,
    Path(index): Path<u32>,
    Json(selection): Json<CaptureSelection>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        use std::io::{Error, ErrorKind};
        let node = std::path::PathBuf::from(format!("/dev/video{index}"));
        let camera = crate::capabilities::discover()?
            .into_iter()
            .find(|camera| camera.device == node)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "camera is no longer available"))?;
        let device = configured_camera(&state)
            .filter(|active| active == &node || camera.stable_paths.contains(active))
            .or_else(|| camera.stable_paths.first().cloned())
            .unwrap_or_else(|| node.clone());
        let mut config = Config::from_json(&serde_json::to_vec(&state.startup_config)?)?;
        let calibration_changed =
            config.select_capture(device, selection.size, selection.fps, selection.encoding);
        config
            .validate()
            .map_err(|message| Error::new(ErrorKind::InvalidInput, message))?;
        crate::capabilities::validate_capture_mode(
            &node,
            selection.size,
            selection.fps,
            selection.encoding,
        )?;
        Ok::<_, Error>(serde_json::json!({
            "config": config,
            "calibration_changed": calibration_changed,
        }))
    })
    .await;
    match result {
        Ok(Ok(config)) => Json(config).into_response(),
        Ok(Err(error)) => pattern_error(
            match error.kind() {
                std::io::ErrorKind::InvalidInput => StatusCode::UNPROCESSABLE_ENTITY,
                std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            },
            &error.to_string(),
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(target_os = "linux")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlEdit {
    value: String,
}

#[cfg(target_os = "linux")]
async fn write_camera_control(
    State(state): State<AppState>,
    Path(id): Path<u32>,
    Json(edit): Json<ControlEdit>,
) -> Response {
    let Some(device) = configured_camera(&state) else {
        return pattern_error(
            StatusCode::CONFLICT,
            "select a V4L2 camera in Vision configuration",
        );
    };
    let Ok(value) = edit.value.parse::<i64>() else {
        return pattern_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "expected an integer control value",
        );
    };
    let Ok(guard) = state.camera_controls.try_lock_owned() else {
        return pattern_error(StatusCode::CONFLICT, "camera controls are busy");
    };
    match tokio::task::spawn_blocking(move || {
        let _guard = guard;
        crate::capabilities::set_control(&device, id, value)
    })
    .await
    {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::InvalidInput => pattern_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "control is inactive, read-only, or outside its supported range",
        ),
        _ => pattern_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "camera did not accept the control change",
        ),
    }
}

#[cfg(target_os = "linux")]
fn configured_camera(state: &AppState) -> Option<std::path::PathBuf> {
    if state.mode["capture"]["backend"] != "v4l2" {
        return None;
    }
    state.mode["capture"]["device"]
        .as_str()
        .map(std::path::PathBuf::from)
}

#[cfg(target_os = "linux")]
async fn lock_camera_color(State(state): State<AppState>) -> Response {
    let Some(device) = configured_camera(&state) else {
        return pattern_error(StatusCode::CONFLICT, "a live V4L2 camera is required");
    };
    if !state.snapshots.read().live {
        return pattern_error(StatusCode::CONFLICT, "a live V4L2 camera is required");
    }
    let Ok(guard) = state.camera_controls.try_lock_owned() else {
        return pattern_error(StatusCode::CONFLICT, "camera controls are busy");
    };
    match tokio::task::spawn_blocking(move || {
        let _guard = guard;
        crate::capabilities::lock_color(&device)
    })
    .await
    {
        Ok(Ok(settings)) => Json(serde_json::json!({
            "exposure_us": settings.exposure_us,
            "temperature_kelvin": settings.temperature_kelvin,
            "controls": settings.startup_controls(),
        }))
        .into_response(),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string()),
        Err(_) => pattern_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "camera control worker failed",
        ),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchRequest {
    rgb: [u8; 3],
    profile: Profile,
}

async fn regional_patch(
    State(state): State<AppState>,
    Json(request): Json<PatchRequest>,
) -> Response {
    if serde_json::to_value(&request.profile.capture).ok().as_ref() != state.mode.get("capture") {
        return pattern_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "profile does not match the running camera mode",
        );
    }
    let result = tokio::task::spawn_blocking(move || {
        let mesh = request.profile.mesh()?;
        let sampler = Sampler::new(&mesh, GRID)?;
        Ok::<_, &'static str>(state.scan.while_idle(|| {
            state
                .calibration
                .issue_patch(request.rgb, sampler, Instant::now())
        }))
    })
    .await;
    match result {
        Ok(Ok(Some(Ok(command)))) => Json(command).into_response(),
        Ok(Ok(Some(Err(error)))) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        Ok(Ok(None)) => pattern_error(StatusCode::CONFLICT, "a grid scan is active"),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn regional_result(State(state): State<AppState>, Path(id): Path<u32>) -> Response {
    match state.calibration.patch_result(id, Instant::now()) {
        Ok(Some(samples)) => {
            Json(serde_json::json!({"samples": samples, "grid": GRID})).into_response()
        }
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(error) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
    }
}

async fn regional_fit(Json(measurements): Json<Measurements>) -> Response {
    match tokio::task::spawn_blocking(move || measurements.fit()).await {
        Ok(Ok(regional)) => Json(regional).into_response(),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn read_color(State(state): State<AppState>) -> Json<Value> {
    let (revision, color) = state.color.read();
    Json(serde_json::json!({"revision": revision, "settings": &*color}))
}

async fn color_profiles(State(state): State<AppState>) -> Json<Value> {
    Json(serde_json::json!(&*state.color_profiles))
}

async fn write_color(State(state): State<AppState>, Json(color): Json<Color>) -> Response {
    color_response(&state.color, color)
}

async fn write_regional(
    State(state): State<AppState>,
    Json(regional): Json<Option<Regional>>,
) -> Response {
    match state.color.apply_regional(regional) {
        Ok(revision) => Json(serde_json::json!({"revision": revision})).into_response(),
        Err(error) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
    }
}

fn color_response(control: &ColorControl, color: Color) -> Response {
    match control.apply(color) {
        Ok(revision) => Json(serde_json::json!({"revision": revision})).into_response(),
        Err(error) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
    }
}

async fn sample_pixels(State(state): State<AppState>, Path(index): Path<usize>) -> Response {
    let snapshot = state.snapshots.read();
    let Some(map) = &snapshot.sampling_map else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(zone) = map.zones().get(index) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let size = map.image_size();
    let width = size[0] as usize;
    let pixels: Vec<_> = zone
        .offsets
        .iter()
        .map(|offset| [offset % width, offset / width])
        .collect();
    Json(serde_json::json!({
        "image_size": size, "index": index, "camera_pixels": pixels,
        "screen_center": zone.center, "missing": zone.missing, "enabled": zone.enabled,
        "crop": snapshot.crop,
    }))
    .into_response()
}

async fn resources(State(state): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || state.resources.read()).await {
        Ok(resources) => Json(resources).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn diagnostic_report(State(state): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || {
        let snapshot = state.snapshots.read();
        let log = state.diagnostics.entries();
        let layout = snapshot.sampling_map.as_ref().map(|map| {
            let zones = map.zones();
            serde_json::json!({
                "zones": zones.len(),
                "disabled": zones.iter().filter(|zone| !zone.enabled).count(),
                "missing_coverage": zones.iter().filter(|zone| zone.enabled && zone.missing != 0).count(),
            })
        });
        serde_json::json!({
            "schema_version": 1,
            "application_version": env!("CARGO_PKG_VERSION"),
            "mode": state.mode,
            "status": &*snapshot,
            "resources": state.resources.read(),
            "layout": layout,
            "events": log,
        })
    }).await {
        Ok(report) => Json(report).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FlickerTrial {
    exposure_us: Option<u32>,
}

async fn start_flicker(State(state): State<AppState>, Json(trial): Json<FlickerTrial>) -> Response {
    if !state.snapshots.read().live {
        return pattern_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "a live camera frame is required",
        );
    }
    if state.flicker.start(Instant::now(), trial.exposure_us) {
        StatusCode::ACCEPTED.into_response()
    } else {
        pattern_error(
            StatusCode::CONFLICT,
            "measurement already running or exposure label is out of range",
        )
    }
}

async fn flicker_result(State(state): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || state.flicker.result(Instant::now())).await {
        Ok(Ok(None)) => StatusCode::ACCEPTED.into_response(),
        Ok(Ok(Some(report))) => Json(report).into_response(),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn backup_config(State(state): State<AppState>) -> Json<Value> {
    Json(state.startup_config)
}

async fn validate_config(body: axum::body::Bytes) -> Response {
    match tokio::task::spawn_blocking(move || Config::from_json(&body)).await {
        Ok(Ok(config)) => Json(config).into_response(),
        Ok(Err(error)) => pattern_error(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string()),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
