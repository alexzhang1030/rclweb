use std::{error::Error, io, time::Duration};

use axum::{Router, routing::get};
use futures_util::{SinkExt, StreamExt};
use rclweb::engine::{AppCommand, AppEvent, ClientEngine, HostEvent, PollOutcome, STD_MSGS_STRING};
use rclwebd::{
  ChannelSpec, EntityId, GatewayConfig, RosBackend,
  qos::{RequestedQos, resolve_effective},
  ros::{EmbeddedRosRuntime, RclBackend},
  support_row_from_env,
};
use tokio::{
  io::{AsyncReadExt, AsyncWriteExt},
  net::TcpStream,
  sync::oneshot,
  time::timeout,
};
use tokio_tungstenite::{
  MaybeTlsStream, WebSocketStream, connect_async,
  tungstenite::{Error as WsError, Message},
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const SECOND_DOMAIN: u8 = 47;
const STATUS_TOPIC: &str = "/rclweb_packaged_host_status";
const STATUS_CHANNEL: u32 = 7;

struct Subscriber {
  socket: Socket,
  engine: ClientEngine,
  buffer_id: u32,
}

impl Subscriber {
  async fn connect(url: &str, row: &str) -> Result<Self> {
    let (socket, _) = connect_async(url).await?;
    let mut peer = Self { socket, engine: ClientEngine::new(), buffer_id: 1 };
    peer.command(AppCommand::Start { transferable_arraybuffer: true, webtransport: false }).await?;
    peer.wait_for(|event| matches!(event, AppEvent::BootstrapComplete { .. })).await?;
    peer
      .command(AppCommand::Authenticate {
        correlation: [1; 16],
        scheme: "token".to_owned(),
        token: b"anonymous".to_vec(),
      })
      .await?;
    peer
      .wait_for(|event| {
        matches!(event, AppEvent::SessionReady { support_row, domain_id: SECOND_DOMAIN, .. }
        if support_row == row)
      })
      .await?;
    peer
      .command(AppCommand::Subscribe {
        correlation: [2; 16],
        channel_id: STATUS_CHANNEL,
        topic: STATUS_TOPIC.to_owned(),
        type_name: STD_MSGS_STRING.to_owned(),
        qos_reliability: 1,
        qos_depth: 5,
        domain_id: SECOND_DOMAIN,
      })
      .await?;
    peer
      .wait_for(|event| matches!(event, AppEvent::Subscribed { channel_id: STATUS_CHANNEL, .. }))
      .await?;
    Ok(peer)
  }

  async fn command(&mut self, command: AppCommand) -> Result<()> {
    let outcome = self.engine.poll(vec![HostEvent::Command(command)]);
    self.flush(outcome).await?;
    Ok(())
  }

  async fn flush(&mut self, outcome: PollOutcome) -> Result<Vec<AppEvent>> {
    for outbound in outcome.outbound {
      self.socket.send(Message::Binary(outbound.bytes.into())).await?;
    }
    for event in &outcome.events {
      match event {
        AppEvent::Error { code, message } | AppEvent::SubscribeFailed { code, message, .. } => {
          return Err(io::Error::other(format!("subscriber rejected ({code}): {message}")).into());
        }
        _ => {}
      }
    }
    Ok(outcome.events)
  }

  async fn read_frame(&mut self, message: Message) -> Result<Vec<AppEvent>> {
    match message {
      Message::Binary(bytes) => {
        let outcome = self.engine.poll_ws_bytes(self.buffer_id, bytes.to_vec());
        self.buffer_id += 1;
        self.flush(outcome).await
      }
      Message::Close(_) => Err(io::Error::other("subscriber closed early").into()),
      _ => Ok(Vec::new()),
    }
  }

  async fn wait_for(&mut self, predicate: impl Fn(&AppEvent) -> bool) -> Result<()> {
    while let Some(message) = self.socket.next().await {
      if self.read_frame(message?).await?.iter().any(&predicate) {
        return Ok(());
      }
    }
    Err(io::Error::other("subscriber ended before expected event").into())
  }

  async fn verify_sample(
    &mut self,
    publisher: &RclBackend,
    entity: EntityId,
    expected: &str,
  ) -> Result<()> {
    let payload = ClientEngine::encode_std_msgs_string(expected).map_err(io::Error::other)?;
    // Retry publishes while DDS discovers the separate node. The only accepted
    // value is this call's marker, so an earlier queued sample cannot pass.
    for _ in 0..50 {
      publisher.publish(entity, payload.clone().into()).await?;
      match timeout(Duration::from_millis(150), self.socket.next()).await {
        Err(_) => continue,
        Ok(None) => return Err(io::Error::other("sibling socket ended").into()),
        Ok(Some(message)) => {
          for event in self.read_frame(message?).await? {
            if let AppEvent::Sample { channel_id: STATUS_CHANNEL, lease_id, string_data, .. } =
              event
            {
              let release = self.engine.poll(vec![HostEvent::ReleaseLease { lease_id }]);
              self.flush(release).await?;
              if string_data.as_deref() == Some(expected) {
                return Ok(());
              }
            }
          }
        }
      }
    }
    Err(io::Error::other(format!("DDS sample not delivered: {expected}")).into())
  }
}

async fn assert_closed(socket: &mut Socket) -> Result<()> {
  while let Some(message) = socket.next().await {
    if matches!(message?, Message::Close(_)) {
      return Ok(());
    }
  }
  Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
  let expected_row =
    std::env::args().nth(1).ok_or_else(|| io::Error::other("pass the expected support row"))?;
  timeout(Duration::from_secs(35), smoke(&expected_row)).await?
}

async fn smoke(expected_row: &str) -> Result<()> {
  let support_row = support_row_from_env()?;
  assert_eq!(support_row.id, expected_row, "sourced ROS support row");
  let (first, second, ros_publisher) = tokio::task::spawn_blocking(move || {
    let config = |domain_id| GatewayConfig { domain_id, support_row, ..GatewayConfig::default() };
    Ok::<_, rclwebd::BackendError>((
      EmbeddedRosRuntime::start("external_first", config(46))?,
      EmbeddedRosRuntime::start("external_second", config(SECOND_DOMAIN))?,
      RclBackend::spawn(SECOND_DOMAIN)?,
    ))
  })
  .await??;
  let entity = ros_publisher
    .create_publisher(&ChannelSpec {
      channel_id: STATUS_CHANNEL,
      topic: STATUS_TOPIC.to_owned(),
      type_name: STD_MSGS_STRING.to_owned(),
      qos: resolve_effective(&RequestedQos::default()),
    })
    .await?;

  let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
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
  let mut sibling = Subscriber::connect(&second_url, expected_row).await?;
  sibling.verify_sample(&ros_publisher, entity, "before-owner-shutdown").await?;

  first.shutdown().await?;
  assert_closed(&mut first_ws).await?;
  let rejected = connect_async(&first_url).await;
  assert!(matches!(rejected, Err(WsError::Http(response)) if response.status() == 503));
  // New DDS payload is constructed and published only after first.shutdown()
  // completes, on the same browser-protocol socket opened above.
  sibling.verify_sample(&ros_publisher, entity, "after-owner-shutdown").await?;
  second.shutdown().await?;
  assert_closed(&mut sibling.socket).await?;
  ros_publisher.destroy(entity).await;
  tokio::task::spawn_blocking(move || drop(ros_publisher)).await?;

  let mut host = TcpStream::connect(address).await?;
  host.write_all(b"GET /host HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
  let mut response = String::new();
  host.read_to_string(&mut response).await?;
  assert!(response.starts_with("HTTP/1.1 200 OK\r\n") && response.ends_with("host up"));

  stop.send(()).map_err(|_| io::Error::other("host server exited before shutdown"))?;
  serve.await??;
  println!(
    "packaged ROS host: row={expected_row}; closed owner 503, fresh sibling DDS sample, and independent host verified"
  );
  Ok(())
}
