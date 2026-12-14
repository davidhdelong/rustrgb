use std::{
    net::UdpSocket,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use rustrgb_vision::{
    output::{HEADER_BYTES, Output},
    runtime::{Options, SyntheticSource, Worker},
    sampling::{Method, SamplingMap, perimeter},
    synthetic::{Camera, Effects},
    web::{AppState, router},
};
use tower::ServiceExt;

#[test]
fn preview_and_stream_clients_do_not_stop_the_lighting_worker() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let size = [160, 120];
        let camera = move || Camera::new(size, 200., 55., 42).unwrap();
        let mesh = camera().calibration(33, 21).unwrap();
        let layout = perimeter([2, 2, 2, 2], 0, true).unwrap();
        let map = SamplingMap::new(&mesh, size, &layout, [0.02, 0.06], [4, 4]).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mock.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let output = Output::connect(mock.local_addr().unwrap(), layout.len(), 137).unwrap();
        let mut worker = Worker::start(
            move || {
                Ok(SyntheticSource::new(
                    camera(),
                    Duration::from_millis(16),
                    Effects::default(),
                ))
            },
            map,
            Method::Mean,
            Some(output),
            Options::default(),
            Arc::clone(&shutdown),
        )
        .unwrap();
        let app = router(AppState {
            snapshots: worker.snapshots(),
            identification: worker.identification(),
            shutdown: Arc::clone(&shutdown),
            calibration: Default::default(),
            display: Default::default(),
            scan: Default::default(),
            calibration_key: Some(Arc::from("local-test-key")),
            profiles: None,
            color: worker.color_control(),
            diagnostics: worker.diagnostics(),
            startup_config: serde_json::json!({"version":1,"output_enabled":true}),
            flicker: worker.flicker(),
            camera_controls: Default::default(),
            resources: Default::default(),
            color_profiles: Arc::new(Default::default()),
            mode: serde_json::json!({
                "backend":"Synthetic",
                "led_layout": layout,
                "sampling_depths": [0.02,0.06],
                "sampling_density": [4,4],
                "capture":{"backend":"synthetic","device":null,"encoding":"linear_rgb","size": size}
            }),
        });
        let get = |path| {
            app.clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
        };
        assert_eq!(get("/healthz").await.unwrap().status(), StatusCode::OK);
        assert_eq!(get("/patterns").await.unwrap().status(), StatusCode::OK);
        assert_eq!(get("/calibration").await.unwrap().status(), StatusCode::OK);
        assert_eq!(get("/camera").await.unwrap().status(), StatusCode::OK);
        #[cfg(target_os = "linux")]
        {
            let missing = get("/api/v1/cameras/4294967295/capabilities")
                .await
                .unwrap();
            assert_eq!(missing.status(), StatusCode::SERVICE_UNAVAILABLE);
            let missing_capture = app
                .clone()
                .oneshot(
                    Request::post("/api/v1/cameras/4294967295/capture-config")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            r#"{"encoding":"mjpeg","size":[640,480],"fps":60}"#,
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(missing_capture.status(), StatusCode::NOT_FOUND);
            let lock_without_camera = app
                .clone()
                .oneshot(
                    Request::post("/api/v1/camera/lock-color")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(lock_without_camera.status(), StatusCode::CONFLICT);
            let no_hardware = app
                .clone()
                .oneshot(
                    Request::post("/api/v1/camera/controls/1")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"value":"0"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(no_hardware.status(), StatusCode::CONFLICT);
        }

        let mut profile = serde_json::json!({
            "version": 1, "name": "Test geometry",
            "capture":{"backend":"synthetic","device":null,"encoding":"linear_rgb","size": size},
            "grid": [3, 2],
            "observations": [{"x":0,"y":0}, {"x":65,"y":0}, null,
                             {"x":0,"y":90}, {"x":65,"y":90}, {"x":132,"y":90}]
        });
        let validate = |body| {
            app.clone().oneshot(
                Request::post("/api/v1/calibration/validate")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
        };
        let valid = validate(profile.to_string()).await.unwrap();
        assert_eq!(valid.status(), StatusCode::OK);
        let coverage: serde_json::Value =
            serde_json::from_slice(&to_bytes(valid.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(coverage["coverage"]["missing_points"], 1);
        assert_eq!(coverage["led_coverage"]["enabled"], 8);
        assert!(coverage["led_coverage"]["invisible"].as_u64().unwrap() > 0);
        assert_eq!(coverage["coverage"]["valid_triangles"], 3);
        profile["capture"]["size"] = serde_json::json!([640, 480]);
        assert_eq!(
            validate(profile.to_string()).await.unwrap().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            validate(" ".repeat(525_000)).await.unwrap().status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let lan_patterns = app
            .clone()
            .oneshot(
                Request::get("/patterns")
                    .header(header::HOST, "vision.home.arpa:8080")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(lan_patterns.status(), StatusCode::OK);
        for (origin, expected) in [
            ("http://vision.home.arpa:8080", StatusCode::OK),
            (
                "http://another-device.home.arpa:8080",
                StatusCode::FORBIDDEN,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::post("/api/v1/calibration/pattern")
                        .header(header::AUTHORIZATION, "Bearer local-test-key")
                        .header(header::HOST, "vision.home.arpa:8080")
                        .header(header::ORIGIN, origin)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"kind":"black"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        let config = get("/api/v1/config").await.unwrap();
        assert_eq!(config.status(), StatusCode::OK);
        let config: serde_json::Value =
            serde_json::from_slice(&to_bytes(config.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(config["output_enabled"], true);
        for (json, expected) in [
            (r#"{"version":0}"#, StatusCode::OK),
            (r#"{"version":2}"#, StatusCode::UNPROCESSABLE_ENTITY),
            (
                r#"{"output_enabled":true}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::post("/api/v1/config/validate")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::OK {
                let migrated: serde_json::Value =
                    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                        .unwrap();
                assert_eq!(migrated["version"], 1);
                assert_eq!(migrated["output_enabled"], false);
            }
        }
        let event = get("/api/v1/events").await.unwrap();
        assert_eq!(event.headers()[header::CONTENT_TYPE], "text/event-stream");
        let initial_frames = worker.snapshot().frames;
        tokio::time::timeout(Duration::from_secs(2), async {
            while worker.snapshot().frames < initial_frames + 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let preview = get("/api/v1/preview.bmp").await.unwrap();
        assert_eq!(preview.status(), StatusCode::OK);
        assert_eq!(preview.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(preview.headers()[header::CONTENT_TYPE], "image/bmp");
        assert_eq!(
            &to_bytes(preview.into_body(), 500_000).await.unwrap()[..2],
            b"BM"
        );
        let status = get("/api/v1/status").await.unwrap();
        let status: serde_json::Value =
            serde_json::from_slice(&to_bytes(status.into_body(), 65536).await.unwrap()).unwrap();
        assert!(status["sent"].as_u64().unwrap() > 0);
        let report = get("/api/v1/diagnostics").await.unwrap();
        assert_eq!(report.status(), StatusCode::OK);
        let report: serde_json::Value =
            serde_json::from_slice(&to_bytes(report.into_body(), 64_000).await.unwrap()).unwrap();
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["layout"]["zones"], 8);
        assert!(report["status"]["sent"].as_u64().unwrap() > 0);
        assert!(report["events"].is_array());
        assert!(report["status"]["captured"].as_u64().unwrap() >= 4);
        assert_eq!(get("/layout").await.unwrap().status(), StatusCode::OK);
        let sample_map = get("/api/v1/layout/0/pixels").await.unwrap();
        assert_eq!(sample_map.status(), StatusCode::OK);
        let sample_map: serde_json::Value =
            serde_json::from_slice(&to_bytes(sample_map.into_body(), 64_000).await.unwrap())
                .unwrap();
        assert_eq!(sample_map["index"], 0);
        assert_eq!(sample_map["image_size"], serde_json::json!(size));
        assert!(sample_map["camera_pixels"].is_array());
        assert_eq!(
            get("/api/v1/layout/1000/pixels").await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(get("/color").await.unwrap().status(), StatusCode::OK);
        let set_color = |brightness: f32| {
            app.clone().oneshot(
                Request::put("/api/v1/color")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"brightness":brightness}).to_string(),
                    ))
                    .unwrap(),
            )
        };
        assert_eq!(
            set_color(-1.0).await.unwrap().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let valid = set_color(0.0).await.unwrap();
        assert_eq!(valid.status(), StatusCode::OK);
        let body = to_bytes(valid.into_body(), 4096).await.unwrap();
        let revision = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["revision"]
            .as_u64()
            .unwrap();
        let snapshot = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snapshot = worker.snapshot();
                if snapshot.color_revision == revision {
                    break snapshot;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            snapshot
                .before_color
                .iter()
                .flatten()
                .any(|color| *color != [0; 3])
        );
        assert!(snapshot.leds.iter().flatten().all(|color| *color == [0; 3]));
        drop(event);
        assert_eq!(get("/readyz").await.unwrap().status(), StatusCode::OK);
        let identify = |index| {
            app.clone().oneshot(
                Request::post(format!("/api/v1/layout/{index}/identify"))
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        assert_eq!(identify(3).await.unwrap().status(), StatusCode::CONFLICT);
        let cancel_pattern = app
            .clone()
            .oneshot(
                Request::delete("/api/v1/calibration/pattern")
                    .header(header::AUTHORIZATION, "Bearer local-test-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cancel_pattern.status(), StatusCode::NO_CONTENT);
        assert_eq!(identify(8).await.unwrap().status(), StatusCode::NOT_FOUND);
        assert_eq!(identify(3).await.unwrap().status(), StatusCode::NO_CONTENT);
        let mut expected = [0; 24];
        expected[9] = 48;
        let receive = |expected: &[u8]| {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut packet = [0; 64];
            while std::time::Instant::now() < deadline {
                if let Ok(size) = mock.recv(&mut packet)
                    && size == HEADER_BYTES + expected.len()
                    && &packet[HEADER_BYTES..size] == expected
                {
                    assert_eq!(&packet[..4], b"RGB1");
                    return;
                }
            }
            panic!("mock controller did not receive the expected LED colors");
        };
        receive(&expected);
        let cancel = app
            .clone()
            .oneshot(
                Request::delete("/api/v1/layout/identify")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cancel.status(), StatusCode::NO_CONTENT);
        receive(&[0; 24]);
        assert_eq!(identify(3).await.unwrap().status(), StatusCode::NO_CONTENT);
        receive(&expected);
        receive(&[0; 24]);
        shutdown.store(true, Ordering::Relaxed);
        worker.stop().unwrap();
        assert_eq!(
            get("/readyz").await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            get("/api/v1/preview.bmp").await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    });
}
