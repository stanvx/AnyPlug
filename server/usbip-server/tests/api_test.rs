//! Integration tests for the REST API module.
//!
//! These tests spin up a minimal server with a mock device manager and
//! issue HTTP requests to verify response shapes and status codes.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::StatusCode;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use usbip_core::protocol::UsbIpDeviceEntry;
use usbip_server::api::DeviceLister;
use usbip_server::usb_backend::make_test_entry;
use usbip_server::ExportRegistry;

fn access() -> usbip_server::api_access::ApiAccess {
    usbip_server::api_access::ApiAccess::new(
        usbip_server::api_access::TokenSource::Fixed("test-token".into()),
        &[],
        &[],
    )
    .unwrap()
}

// ── Mock device manager ────────────────────────────────────────────

struct MockDeviceManager;

impl DeviceLister for MockDeviceManager {
    fn list_devices(&self) -> Vec<UsbIpDeviceEntry> {
        vec![make_test_entry("1-1", 0x046d, 0xc261), make_test_entry("1-2", 0x8087, 0x0024)]
    }
}

// ── Test fixture ───────────────────────────────────────────────────

/// Helper to build an app for testing.
/// Returns an axum `Router` with a mock device manager injected.
fn test_app() -> axum::Router {
    test_app_with_exports(ExportRegistry::new())
}

/// Build a test app with a pre-populated export registry.
fn test_app_with_exports(exports: Arc<ExportRegistry>) -> axum::Router {
    use usbip_server::api;

    struct FailingImporter;
    impl api::RemoteImporter for FailingImporter {
        fn import(
            &self,
            _host: &str,
            _port: u16,
            _busid: &str,
        ) -> usbip_core::error::UsbIpResult<UsbIpDeviceEntry> {
            Err(usbip_core::error::UsbIpError::from(usbip_core::error::ErrorKind::DeviceNotFound(
                "test fixture".into(),
            )))
        }
        fn abort(&self, _busid: &str) {}
    }

    let state = api::AppState {
        start_time: std::time::Instant::now(),
        exports,
        imports: Arc::default(),
        device_lister: Arc::new(MockDeviceManager),
        mdns_browser: Arc::new(EmptyBrowser),
        remote_importer: Arc::new(FailingImporter),
        config: Arc::new(tokio::sync::RwLock::new(api::ApiConfig {
            bind_address: "0.0.0.0".to_string(),
            port: 3240,
            api_port: 3241,
            encryption_enabled: false,
            server_id: "test-server".to_string(),
            server_name: "test-server".to_string(),
        })),
        latency_tx: usbip_server::api::new_latency_sender(),
    };
    api::build_router(Arc::new(state), access())
}

/// Empty mDNS browser for tests that don't exercise /api/scan.
struct EmptyBrowser;

impl usbip_server::api::MdnsBrowser for EmptyBrowser {
    fn browse(&self, _timeout_secs: u32) -> Vec<usbip_server::api::DiscoveredServer> {
        Vec::new()
    }
}

/// Convenience: issue a GET and return the JSON body as a `serde_json::Value`.
async fn get_json(router: axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    use axum::body::Body;
    use tower::util::ServiceExt;

    let req = axum::http::Request::builder()
        .header("host", "localhost")
        .header("authorization", "Bearer test-token")
        .uri(path)
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status();
    let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body_bytes)
        .unwrap_or_else(|e| panic!("JSON parse error on {}: {} — body: {:?}", path, e, body_bytes));
    (status, json)
}

// ── Helpers ─────────────────────────────────────────────────────────

/// Convenience: issue a POST with JSON body and return the response.
async fn post_json(
    router: axum::Router,
    path: &str,
    body: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    use axum::body::Body;
    use tower::util::ServiceExt;

    let req = axum::http::Request::builder()
        .header("host", "localhost")
        .header("authorization", "Bearer test-token")
        .uri(path)
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();

    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status();
    let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body_bytes)
        .unwrap_or_else(|e| panic!("JSON parse error on {}: {} — body: {:?}", path, e, body_bytes));
    (status, json)
}

/// Assert that a JSON value is a structured error with correlation_id, category, and message.
fn assert_structured_error(body: &serde_json::Value) {
    assert!(
        body.get("correlation_id").and_then(|v| v.as_str()).is_some(),
        "error must have correlation_id"
    );
    assert!(body.get("category").and_then(|v| v.as_str()).is_some(), "error must have category");
    assert!(body.get("message").and_then(|v| v.as_str()).is_some(), "error must have message");
    let cid = body["correlation_id"].as_str().unwrap();
    assert_eq!(cid.len(), 36, "correlation_id must be a UUID string");
}

// ── Tests ──────────────────────────────────────────────────────────

/// `GET /api/status` returns 200 with uptime, connections, URB throughput, error count.
#[tokio::test]
async fn test_get_status_returns_200() {
    let app = test_app();
    let (status, body) = get_json(app, "/api/status").await;

    assert_eq!(status, StatusCode::OK);

    // Verify shape
    assert!(
        body.get("uptime_seconds").and_then(|v| v.as_f64()).is_some(),
        "uptime_seconds must be present and numeric"
    );
    assert_eq!(body["active_connections"], serde_json::json!(0));
    assert_eq!(body["urb_throughput"], serde_json::json!(0));
    assert_eq!(body["error_count"], serde_json::json!(0));
    assert!(body.get("status").and_then(|v| v.as_str()) == Some("running"));
}

/// `GET /api/devices` returns 200 with device list.
#[tokio::test]
async fn test_get_devices_returns_200() {
    let app = test_app();
    let (status, body) = get_json(app, "/api/devices").await;

    assert_eq!(status, StatusCode::OK);

    let devices = body.as_array().expect("/api/devices should return an array");
    assert_eq!(devices.len(), 2, "should have 2 mock devices");

    let first = &devices[0];
    assert_eq!(first["vid"], 0x046d);
    assert_eq!(first["pid"], 0xc261);
    assert_eq!(first["busid"], "1-1");
    assert!(first.get("status").and_then(|v| v.as_str()) == Some("available"));

    let second = &devices[1];
    assert_eq!(second["vid"], 0x8087);
    assert_eq!(second["pid"], 0x0024);
    assert_eq!(second["busid"], "1-2");
}

/// `GET /api/config` returns 200 with redacted configuration.
#[tokio::test]
async fn test_get_config_returns_200() {
    let app = test_app();
    let (status, body) = get_json(app, "/api/config").await;

    assert_eq!(status, StatusCode::OK);

    assert_eq!(body["bind_address"], "0.0.0.0");
    assert_eq!(body["port"], 3240);
    assert_eq!(body["encryption_enabled"], false);
}

/// `POST /api/connect` surfaces importer failures as a structured error
/// (5xx + `correlation_id` + `category` + `message`).
#[tokio::test]
async fn test_post_connect_reports_importer_failure() {
    let app = test_app();
    let (status, body) = post_json(
        app,
        "/api/connect",
        &serde_json::json!({
            "host": "192.168.1.100",
            "port": 3240,
            "busid": "1-1"
        }),
    )
    .await;

    // The fixture's `FailingImporter` returns a permanent error, so the
    // handler responds 500 with a structured `ApiErrorResponse`.
    assert!(status.is_server_error(), "expected a 5xx failure, got {}", status);
    assert_structured_error(&body);
}

/// `POST /api/disconnect` for an unknown busid returns 404 with a
/// structured `ApiErrorResponse`.
#[tokio::test]
async fn test_post_disconnect_unknown_device_returns_404() {
    let app = test_app();
    let (status, body) = post_json(
        app,
        "/api/disconnect",
        &serde_json::json!({
            "busid": "1-1"
        }),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_structured_error(&body);
}

/// `POST /api/disconnect` for a local device ends the remote client's session.
#[tokio::test]
async fn test_post_disconnect_ends_export_session() {
    let exports = ExportRegistry::new();
    let session = CancellationToken::new();
    let _reserved = exports
        .reserve(
            SocketAddr::from(([192, 168, 1, 5], 45231)),
            make_test_entry("1-1", 0x046d, 0xc261),
            session.clone(),
        )
        .unwrap();
    let app = test_app_with_exports(exports);
    let (status, _) =
        post_json(app, "/api/disconnect", &serde_json::json!({ "busid": "1-1" })).await;
    assert_eq!(status, StatusCode::OK);
    assert!(session.is_cancelled());
}

/// All error responses should include correlation_id, category, and message.
#[tokio::test]
async fn test_unknown_route_returns_404() {
    use axum::body::Body;
    use tower::util::ServiceExt;

    let app = test_app();
    let req = axum::http::Request::builder()
        .header("host", "localhost")
        .header("authorization", "Bearer test-token")
        .uri("/api/nonexistent")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// `GET /api/openapi.json` returns 200 with valid OpenAPI spec.
#[tokio::test]
async fn test_get_openapi_returns_200() {
    let app = test_app();
    let (status, body) = get_json(app, "/api/openapi.json").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["openapi"], "3.1.0", "must be OpenAPI 3.1.0");
    assert_eq!(body["info"]["title"], "AnyPlug USB/IP Server API");
    assert!(body["paths"].is_object(), "paths must be present");
    assert!(body["paths"].get("/api/status").is_some(), "status endpoint must be documented");
    assert!(body["paths"].get("/api/devices").is_some(), "devices endpoint must be documented");
    assert!(body["paths"].get("/api/events").is_some(), "events endpoint must be documented");
}

/// Exported device shows status "exported" and connected_client is set.
#[tokio::test]
async fn test_exported_device_shows_client() {
    use std::net::SocketAddrV4;

    let exports = ExportRegistry::new();
    let device = make_test_entry("1-1", 0x046d, 0xc261);
    let addr: SocketAddr = SocketAddr::V4(SocketAddrV4::new([192, 168, 1, 5].into(), 45231));
    let _reserved = exports.reserve(addr, device, CancellationToken::new()).unwrap();

    let app = test_app_with_exports(exports);
    let (status, body) = get_json(app, "/api/devices").await;

    assert_eq!(status, StatusCode::OK);

    let devices = body.as_array().expect("/api/devices should return an array");
    assert_eq!(devices.len(), 2, "should still list all devices");

    // First device (1-1) should be exported
    let first = &devices[0];
    assert_eq!(first["busid"], "1-1");
    assert_eq!(first["status"], "exported");
    assert_eq!(first["connected_client"], "192.168.1.5:45231");

    // Second device (1-2) should still be available
    let second = &devices[1];
    assert_eq!(second["busid"], "1-2");
    assert_eq!(second["status"], "available");
    assert!(second["connected_client"].is_null());
}

/// `POST /api/connect` against a working importer returns 200 with the
/// device entry shape and records the import. The
/// audit's acceptance criterion: the importer is actually called with
/// the host/port/busid from the request body, and the response carries
/// the imported VID/PID.
#[tokio::test]
async fn test_post_connect_calls_importer_and_records_import() {
    use usbip_server::api::RemoteImporter;

    struct RecordingImporter {
        seen: std::sync::Arc<std::sync::Mutex<Vec<(String, u16, String)>>>,
        entry: UsbIpDeviceEntry,
    }
    impl RemoteImporter for RecordingImporter {
        fn import(
            &self,
            host: &str,
            port: u16,
            busid: &str,
        ) -> usbip_core::error::UsbIpResult<UsbIpDeviceEntry> {
            // Test version: push to a Vec so the test can assert the
            // call happened. The trait method is synchronous so a
            // std::sync::Mutex is the right primitive.
            self.seen.lock().unwrap().push((host.into(), port, busid.into()));
            Ok(self.entry.clone())
        }
        fn abort(&self, _busid: &str) {}
    }

    let seen: std::sync::Arc<std::sync::Mutex<Vec<(String, u16, String)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let entry = make_test_entry("1-1", 0x046d, 0xc261);
    let imports: Arc<Mutex<HashMap<String, (SocketAddr, UsbIpDeviceEntry)>>> = Arc::default();

    let state = usbip_server::api::AppState {
        start_time: std::time::Instant::now(),
        exports: ExportRegistry::new(),
        imports: imports.clone(),
        device_lister: Arc::new(MockDeviceManager),
        mdns_browser: Arc::new(EmptyBrowser),
        remote_importer: Arc::new(RecordingImporter { seen: seen.clone(), entry }),
        config: Arc::new(tokio::sync::RwLock::new(usbip_server::api::ApiConfig {
            bind_address: "0.0.0.0".to_string(),
            port: 3240,
            api_port: 3241,
            encryption_enabled: false,
            server_id: "test-server".to_string(),
            server_name: "test-server".to_string(),
        })),
        latency_tx: usbip_server::api::new_latency_sender(),
    };
    let app = usbip_server::api::build_router(Arc::new(state), access());

    let (status, body) = post_json(
        app,
        "/api/connect",
        &serde_json::json!({
            "host": "192.168.1.21",
            "port": 3240,
            "busid": "1-1"
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "imported");
    assert_eq!(body["busid"], "1-1");
    assert_eq!(body["vid"], 0x046d);
    assert_eq!(body["pid"], 0xc261);

    // The importer must have been called with the request's host/port/busid.
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "importer should be called exactly once");
    assert_eq!(calls[0].0, "192.168.1.21");
    assert_eq!(calls[0].1, 3240);
    assert_eq!(calls[0].2, "1-1");

    // Recorded as an import, so the local device 1-1 stays available.
    let peer = imports.lock().await["1-1"].0;
    assert_eq!(peer.to_string(), "192.168.1.21:3240");
}

/// `POST /api/disconnect` for an imported device calls `RemoteImporter::abort`
/// with the busid and returns 200. The audit's acceptance criterion:
/// disconnect must signal the running importer, not just drop the
/// bookkeeping entry.
#[tokio::test]
async fn test_post_disconnect_calls_importer_abort() {
    use usbip_server::api::RemoteImporter;

    struct AbortRecordingImporter {
        aborted: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl RemoteImporter for AbortRecordingImporter {
        fn import(
            &self,
            _host: &str,
            _port: u16,
            _busid: &str,
        ) -> usbip_core::error::UsbIpResult<UsbIpDeviceEntry> {
            Err(usbip_core::error::UsbIpError::from(usbip_core::error::ErrorKind::DeviceNotFound(
                "unused".into(),
            )))
        }
        fn abort(&self, busid: &str) {
            self.aborted.lock().unwrap().push(busid.into());
        }
    }

    let aborted: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let entry = make_test_entry("1-1", 0x046d, 0xc261);
    let mut imports = HashMap::new();
    imports.insert("1-1".to_string(), (SocketAddr::from(([127, 0, 0, 1], 0)), entry));

    let state = usbip_server::api::AppState {
        start_time: std::time::Instant::now(),
        exports: ExportRegistry::new(),
        imports: Arc::new(Mutex::new(imports)),
        device_lister: Arc::new(MockDeviceManager),
        mdns_browser: Arc::new(EmptyBrowser),
        remote_importer: Arc::new(AbortRecordingImporter { aborted: aborted.clone() }),
        config: Arc::new(tokio::sync::RwLock::new(usbip_server::api::ApiConfig {
            bind_address: "0.0.0.0".to_string(),
            port: 3240,
            api_port: 3241,
            encryption_enabled: false,
            server_id: "test-server".to_string(),
            server_name: "test-server".to_string(),
        })),
        latency_tx: usbip_server::api::new_latency_sender(),
    };
    let app = usbip_server::api::build_router(Arc::new(state), access());

    let (status, body) =
        post_json(app, "/api/disconnect", &serde_json::json!({"busid": "1-1"})).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "disconnected");
    assert_eq!(body["busid"], "1-1");

    let calls = aborted.lock().unwrap();
    assert_eq!(calls.len(), 1, "importer.abort() should be called exactly once");
    assert_eq!(calls[0], "1-1");
}
