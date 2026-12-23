use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

// HAOS transition: reject untrusted FnOS identity headers.
// Configure a long random token via UFANCTL_API_TOKEN in the service environment.
// A future trusted Ingress proxy must inject the token and strip any incoming Authorization header.
pub async fn require_gateway_admin(request: Request, next: Next) -> Response {
    let expected = match std::env::var("UFANCTL_API_TOKEN") {
        Ok(value) if value.len() >= 32 && value.is_ascii() => value,
        _ => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "API authentication not configured",
            )
                .into_response()
        }
    };
    let supplied = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    // Compare full lengths and all bytes without early exit.
    let a = expected.as_bytes();
    let b = supplied.as_bytes();
    let mut difference = a.len() ^ b.len();
    for i in 0..a.len() {
        difference |= (a[i] ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    if difference != 0 {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    next.run(request).await
}
