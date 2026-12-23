mod common;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use common::{fixture, fixture_with_fan};
use http_body_util::BodyExt;
use tower::ServiceExt;
use u_fanctl::version;

// Test-only value. Set the same value in the CI test step environment.
const TEST_TOKEN: &str = "test-only-u-fanctl-api-token-0123456789abcdef";

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let response = app.clone().oneshot(request).await.expect("发送请求");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("读取响应体")
        .to_bytes();
    (status, headers, String::from_utf8_lossy(&body).to_string())
}
fn admin_request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {TEST_TOKEN}"))
        .body(Body::empty())
        .expect("构造请求")
}
#[tokio::test]
async fn health_is_anonymous() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/api/health")
        .body(Body::empty())
        .unwrap();
    let (status, headers, body) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "ok");
    assert_eq!(headers["content-type"], "text/plain");
}
#[tokio::test]
async fn missing_token_is_unauthorized() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/api/v1/system")
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn invalid_token_is_unauthorized() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/api/v1/system")
        .header("authorization", "Bearer invalid")
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn forged_fnos_admin_headers_are_rejected() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/api/v1/system")
        .header("X-Trim-Userid", "1")
        .header("X-Trim-Isadmin", "true")
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn admin_can_read_system() {
    let fixture = fixture();
    let (status, _, body) = send(&fixture.app, admin_request("/api/v1/system")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(version::CURRENT));
}
#[tokio::test]
async fn prefixed_api_works() {
    let fixture = fixture();
    let (status, _, body) = send(&fixture.app, admin_request("/app/u-fanctl/api/v1/system")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(version::CURRENT));
}
#[tokio::test]
async fn trailing_slash_is_accepted() {
    let fixture = fixture();
    let (status, _, _) = send(&fixture.app, admin_request("/api/v1/system/")).await;
    assert_eq!(status, StatusCode::OK);
}
#[tokio::test]
async fn unknown_api_returns_404() {
    let fixture = fixture();
    let (status, _, _) = send(&fixture.app, admin_request("/api/v1/missing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn gateway_prefix_serves_index_without_redirect() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/app/u-fanctl")
        .body(Body::empty())
        .unwrap();
    let (status, headers, body) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"]
        .to_str()
        .unwrap_or("")
        .starts_with("text/html"));
    assert!(body.contains("u-fanctl"));
}
#[tokio::test]
async fn spa_route_falls_back_to_index() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/app/u-fanctl/control-view")
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("u-fanctl"));
}
#[tokio::test]
async fn assets_are_cached() {
    let fixture = fixture();
    let request = Request::builder()
        .uri("/app/u-fanctl/assets/app.js")
        .body(Body::empty())
        .unwrap();
    let (status, headers, body) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(body, "console.log(1)");
}
#[tokio::test]
async fn curve_defaults_returns_eight_points() {
    let fixture = fixture();
    let (status, _, body) = send(&fixture.app, admin_request("/api/v1/curve?defaults=true")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches("\"temperature\"").count(), 8);
}
#[tokio::test]
async fn invalid_curve_is_rejected() {
    let fixture = fixture();
    let request = Request::builder()
        .method("PUT")
        .uri("/api/v1/curve")
        .header("authorization", format!("Bearer {TEST_TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"points":[{"temperature":40,"speed":50},{"temperature":40,"speed":60}]}"#,
        ))
        .unwrap();
    let (status, _, body) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("曲线温度必须递增"));
}
#[tokio::test]
async fn manual_control_updates_fan_speed() {
    let fixture = fixture();
    let request = Request::builder()
        .method("PUT")
        .uri("/api/v1/control")
        .header("authorization", format!("Bearer {TEST_TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"manual":true,"manualSpeed":50}"#))
        .unwrap();
    let (status, _, _) = send(&fixture.app, request).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(fixture.fan.speed(), 50);
}
#[tokio::test]
async fn device_reports_i2c_state() {
    let fixture = fixture();
    let (status, _, body) = send(&fixture.app, admin_request("/api/v1/device")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"i2cValid":true}"#);
}
#[tokio::test]
async fn device_reports_invalid_i2c() {
    let fixture = fixture_with_fan(false);
    let (status, _, body) = send(&fixture.app, admin_request("/api/v1/device")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"i2cValid":false}"#);
}
