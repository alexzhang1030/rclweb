use std::{error::Error, io, time::Duration};

use axum::{Router, routing::get};
use futures_util::{SinkExt, StreamExt};
use rclwebd::{GatewayConfig, ros::EmbeddedRosRuntime, support_row_from_env};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};
use tokio_tungstenite::{
  connect_async,
  tungstenite::{Error as WsError, Message},
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

#[tokio::main]
async fn main() -> Result<()> {
  let expected_row =
    std::env::args().nth(1).ok_or_else(|| io::Error::other("pass the expected support row"))?;
  timeout(Duration::from_secs(25), smoke(&expected_row)).await?
}

async fn smoke(expected_row: &str) -> Result<()> {
  let support_row = support_row_from_env()?;
  assert_eq!(support_row.id, expected_row, "sourced ROS support row");
  let (first, second) = tokio::task::spawn_blocking(move || {
    let config = || GatewayConfig { support_row, ..GatewayConfig::default() };
    Ok::<_, rclwebd::BackendError>((
      EmbeddedRosRuntime::start("external_first", config())?,
      EmbeddedRosRuntime::start("external_second", config())?,
    ))
  })
  .await??;

  let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
  let address = listener.local_addr()?;
  let app = Router::new()
    .route("/host", get(|| async { "host up" }))
    .nest("/first", first.session_router())
    .nest("/second", second.session_router());
  let (stop, stopped) = oneshot::channel();
  let serve = tokio::spawn(async move {
    axum::serve(listener, app)
      .with_graceful_shutdown(async {
        let _ = stopped.await;
      })
      .await
  });
  let first_url = format!("ws://{address}/first/ws");
  let second_url = format!("ws://{address}/second/ws");
  let (mut first_ws, _) = connect_async(&first_url).await?;
  let (mut second_ws, _) = connect_async(&second_url).await?;

  first.shutdown().await?;
  assert!(matches!(first_ws.next().await, Some(Ok(Message::Close(_))) | None));
  let rejected = connect_async(&first_url).await;
  assert!(matches!(rejected, Err(WsError::Http(response)) if response.status() == 503));

  // Verify the same socket survives, not merely that the router accepts a reconnect.
  second_ws.send(Message::Ping(b"sibling-alive".as_slice().into())).await?;
  assert!(
    matches!(second_ws.next().await, Some(Ok(Message::Pong(bytes))) if bytes.as_ref() == b"sibling-alive")
  );
  second.shutdown().await?;
  assert!(matches!(second_ws.next().await, Some(Ok(Message::Close(_))) | None));

  // The host listener is independent of both owners.
  let mut host = tokio::net::TcpStream::connect(address).await?;
  use tokio::io::{AsyncReadExt, AsyncWriteExt};
  host.write_all(b"GET /host HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
  let mut response = String::new();
  host.read_to_string(&mut response).await?;
  assert!(response.starts_with("HTTP/1.1 200 OK\r\n") && response.ends_with("host up"));

  stop.send(()).map_err(|_| io::Error::other("host server exited before shutdown"))?;
  serve.await??;
  println!(
    "external Axum host: row={expected_row}; owner 503, live sibling and independent host verified"
  );
  Ok(())
}
