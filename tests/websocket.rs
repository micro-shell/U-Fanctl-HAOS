mod common;
use futures_util::StreamExt;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};

const TEST_TOKEN: &str = "test-only-u-fanctl-api-token-0123456789abcdef";

#[tokio::test]
async fn websocket_requires_bearer_token() {
    let fixture = common::fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let address = listener.local_addr().expect("读取地址");
    let app = fixture.app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("ws://{address}/api/v1/ws/status");
    let error = connect_async(url.as_str())
        .await
        .expect_err("无 Token 应被拒绝");
    match error {
        Error::Http(response) => assert_eq!(response.status().as_u16(), 401),
        other => panic!("意外错误: {other:?}"),
    }
    server.abort();
}

#[tokio::test]
async fn websocket_rejects_forged_fnos_headers() {
    let fixture = common::fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let address = listener.local_addr().expect("读取地址");
    let app = fixture.app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("ws://{address}/api/v1/ws/status");
    let mut request = url.as_str().into_client_request().expect("构造升级请求");
    request
        .headers_mut()
        .insert("X-Trim-Userid", "1".parse().unwrap());
    request
        .headers_mut()
        .insert("X-Trim-Isadmin", "true".parse().unwrap());
    let error = connect_async(request)
        .await
        .expect_err("伪造 FnOS 身份不应通过");
    match error {
        Error::Http(response) => assert_eq!(response.status().as_u16(), 401),
        other => panic!("意外错误: {other:?}"),
    }
    server.abort();
}

#[tokio::test]
async fn websocket_streams_status() {
    let fixture = common::fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let address = listener.local_addr().expect("读取地址");
    let app = fixture.app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("ws://{address}/api/v1/ws/status");
    let mut request = url.as_str().into_client_request().expect("构造升级请求");
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {TEST_TOKEN}")
            .parse()
            .expect("Token Header"),
    );
    let (mut socket, response) = connect_async(request).await.expect("建立连接");
    assert_eq!(response.status().as_u16(), 101);
    let frame = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("等待状态帧超时")
        .expect("连接提前结束")
        .expect("读取帧失败");
    let text = match frame {
        Message::Text(text) => text.to_string(),
        other => panic!("意外帧: {other:?}"),
    };
    let status: serde_json::Value = serde_json::from_str(&text).expect("解析状态 JSON");
    assert!(status.get("cpuTemperature").is_some());
    assert_eq!(status["controlSource"], "cpu");
    assert_eq!(status["i2cValid"], true);
    socket.close(None).await.expect("关闭连接");
    server.abort();
}
