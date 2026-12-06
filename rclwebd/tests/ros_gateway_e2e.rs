//! End-to-end walking-skeleton evidence over real rcl (row J-FT): a live
//! `ros2 topic pub` talker reaches a WebSocket client through the gateway,
//! and a WebSocket publish crosses DDS back into the gateway.
//!
//! Requires `--features ros` and a sourced ROS 2 Jazzy environment
//! (`just ros-test`). Domain 44 isolates the traffic.

#![cfg(feature = "ros")]

mod common;

use common::{TestClient, corr};
use rclweb::{
  BootstrapRecord, CdrEndian, CdrReader, CdrWriter, FramePayload, OPCODE_CONTROL_CBOR,
  OPCODE_ROS_SAMPLE, parse_frame,
};
use rclwebd::ros::{EmbeddedRosRuntime, RclBackend};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DOMAIN: u8 = 44;
const TALKER_TEXT: &str = "Hello World: rclwebd e2e";

async fn start_rcl_gateway() -> String {
  let backend = Arc::new(RclBackend::spawn(DOMAIN).expect("rcl init"));
  let config = Arc::new(rclwebd::GatewayConfig {
    gateway_instance_id: "gw-e2e".to_owned(),
    domain_id: DOMAIN,
    ..rclwebd::GatewayConfig::default()
  });
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
  let addr = listener.local_addr().expect("local addr").to_string();
  tokio::spawn(async move {
    let _ = rclwebd::serve(listener, config, backend).await;
  });
  addr
}

fn start_talker() -> Child {
  Command::new("ros2")
    .args([
      "topic",
      "pub",
      "--rate",
      "10",
      "/chatter",
      "std_msgs/msg/String",
      &format!("{{data: '{TALKER_TEXT}'}}"),
    ])
    .env("ROS_DOMAIN_ID", DOMAIN.to_string())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .expect("spawn ros2 topic pub (sourced ROS 2 environment required)")
}

async fn ready(client: &mut TestClient) {
  let record = client.bootstrap(&TestClient::default_hello()).await;
  assert!(matches!(record, BootstrapRecord::ServerHello(_)));
  client.send_control(&TestClient::authenticate_msg(&corr(0x01))).await;
  let (_, effects) = client.recv_ingested().await.expect("session ready");
  assert!(effects.entered_ready);
  // GraphSnapshot (kind 3) follows SessionReady before any OpenChannel.
  let (bytes, _) = client.recv_ingested().await.expect("graph snapshot");
  let frame = parse_frame(&bytes, None).expect("parse graph snapshot");
  let FramePayload::Control(msg) = frame.payload else {
    panic!("expected control GraphSnapshot");
  };
  assert_eq!(msg.kind, 3, "GraphSnapshot");
}

async fn open_ready_channel(
  client: &mut TestClient,
  channel_id: u32,
  operation_kind: u64,
  topic: &str,
) {
  open_ready_channel_for_domain(client, channel_id, operation_kind, topic, DOMAIN).await;
}

async fn open_ready_channel_for_domain(
  client: &mut TestClient,
  channel_id: u32,
  operation_kind: u64,
  topic: &str,
  domain_id: u8,
) {
  client
    .send_control(&TestClient::open_topic_msg_on_domain(
      &corr(channel_id as u8),
      channel_id,
      operation_kind,
      topic,
      "std_msgs/msg/String",
      1,
      domain_id,
    ))
    .await;
  // Skip GraphDelta (kind 4) from a prior OpenChannel; take ChannelReady (9).
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    assert!(Instant::now() < deadline, "ChannelReady timeout");
    let (bytes, _) = client.recv_ingested().await.expect("channel ready");
    let frame = parse_frame(&bytes, None).expect("parse channel ready");
    let FramePayload::Control(msg) = frame.payload else {
      panic!("expected control payload");
    };
    if msg.kind == 4 {
      continue;
    }
    assert_eq!(msg.kind, 9, "ChannelReady");
    match msg.fields.get(&33) {
      Some(rclweb::CborValue::Unsigned(0)) => return,
      other => panic!("channel {channel_id} not allowed: result {other:?} ({msg:?})"),
    }
  }
}

/// Decode a ROS_SAMPLE string, or `None` when the frame is control (e.g. GraphDelta).
fn try_decode_sample_string(bytes: &[u8]) -> Option<(u32, u64, String)> {
  let frame = parse_frame(bytes, None).expect("parse frame");
  if frame.opcode == OPCODE_CONTROL_CBOR {
    return None;
  }
  assert_eq!(frame.opcode, OPCODE_ROS_SAMPLE);
  assert_ne!(frame.flags & 0x0001, 0, "reliable channel sets ROS_RELIABLE");
  let FramePayload::Application(payload) = frame.payload else {
    panic!("expected application payload");
  };
  let mut reader = CdrReader::open_default(payload).expect("open cdr");
  let text = reader.read_string(None).expect("read string");
  Some((frame.channel_id, frame.sequence, text))
}

#[tokio::test]
async fn live_talker_reaches_websocket_client_and_publish_crosses_dds() {
  let addr = start_rcl_gateway().await;
  let mut talker = start_talker();

  // Run the body in a task so a panic still reaches the talker cleanup.
  let body = tokio::spawn(async move {
    let mut client = TestClient::connect(&addr).await;
    ready(&mut client).await;

    // Direction 1: live ROS talker → gateway → WebSocket client.
    open_ready_channel(&mut client, 7, 0, "/chatter").await;
    let mut expected_seq = 0u64;
    let deadline = Instant::now() + Duration::from_secs(30);
    while expected_seq < 3 {
      assert!(Instant::now() < deadline, "no talker samples within 30s");
      let Some((bytes, _)) = client.recv_ingested().await else {
        panic!("connection closed while waiting for samples");
      };
      let Some((channel_id, sequence, text)) = try_decode_sample_string(&bytes) else {
        continue; // GraphDelta / other control after OpenChannel
      };
      assert_eq!(channel_id, 7);
      assert_eq!(sequence, expected_seq, "contiguous reliable sequence");
      assert_eq!(text, TALKER_TEXT);
      expected_seq += 1;
    }

    // Direction 2: WebSocket publish → gateway → DDS → gateway →
    // WebSocket subscribe (round trip through real rcl entities).
    open_ready_channel(&mut client, 8, 0, "/rclwebd_e2e_echo").await;
    open_ready_channel(&mut client, 9, 1, "/rclwebd_e2e_echo").await;
    let mut writer = CdrWriter::new_default(CdrEndian::Little).expect("writer");
    writer.write_string("echo through dds", None).expect("write string");
    let message = writer.to_bytes();

    let mut publish_seq = 0u64;
    let deadline = Instant::now() + Duration::from_secs(20);
    let echoed = loop {
      assert!(Instant::now() < deadline, "no echo within 20s");
      client.send_sample(9, publish_seq, true, &message).await;
      publish_seq += 1;
      match tokio::time::timeout(Duration::from_millis(500), client.recv_ingested()).await {
        Ok(Some((bytes, _))) => {
          if try_decode_sample_string(&bytes).is_some() {
            break bytes;
          }
        }
        Ok(None) => panic!("connection closed while waiting for echo"),
        Err(_) => continue,
      }
    };
    let (channel_id, _, text) = try_decode_sample_string(&echoed).expect("echo sample");
    assert_eq!(channel_id, 8, "echo arrives on the subscribe channel");
    assert_eq!(text, "echo through dds");
  });
  let result = body.await;

  let _ = talker.kill();
  let _ = talker.wait();
  result.expect("e2e body");
}

const EMBEDDED_TOPIC: &str = "/rclweb_embedded_status";
const FIRST_DOMAIN: u8 = 46;
const SECOND_DOMAIN: u8 = 47;

struct StatusTalker(Child);

impl StatusTalker {
  fn start(domain_id: u8, value: &str) -> Self {
    Self(
      Command::new("ros2")
        .args([
          "topic",
          "pub",
          "--rate",
          "5",
          EMBEDDED_TOPIC,
          "std_msgs/msg/String",
          &format!("{{data: '{value}'}}"),
        ])
        .env("ROS_DOMAIN_ID", domain_id.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start live Jazzy status talker"),
    )
  }
}

impl Drop for StatusTalker {
  fn drop(&mut self) {
    let _ = self.0.kill();
    let _ = self.0.wait();
  }
}

fn owned_runtime(domain_id: u8, name: &str) -> EmbeddedRosRuntime {
  use rclwebd::{AclMode, AclOperation, AclPolicy, AclRule, GatewayConfig};
  EmbeddedRosRuntime::start(
    name,
    GatewayConfig {
      gateway_instance_id: name.to_owned(),
      domain_id,
      support_row: rclwebd::support_row_from_env().expect("ROS support row"),
      acl_mode: AclMode::Enforce,
      acl: Some(AclPolicy {
        revision: None,
        rules: vec![AclRule {
          subjects: vec!["anonymous".to_owned()],
          operations: vec![AclOperation::Subscribe],
          names: vec![EMBEDDED_TOPIC.to_owned()],
        }],
      }),
      ..GatewayConfig::default()
    },
  )
  .expect("start independent native ROS context")
}

async fn next_status(peer: &mut TestClient) -> String {
  loop {
    let (bytes, _) = peer.recv_ingested().await.expect("live status connection");
    if let Some((channel, _, status)) = try_decode_sample_string(&bytes) {
      assert_eq!(channel, 7);
      return status;
    }
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn embedded_ros_contexts_shutdown_independently_on_one_host() {
  let first = owned_runtime(FIRST_DOMAIN, "embedded_first");
  let second = owned_runtime(SECOND_DOMAIN, "embedded_second");
  let _first_talker = StatusTalker::start(FIRST_DOMAIN, "first-domain");
  let second_talker = StatusTalker::start(SECOND_DOMAIN, "second-domain");
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("host bind");
  let addr = listener.local_addr().expect("host address").to_string();
  let app = axum::Router::new()
    .nest("/first", first.session_router())
    .nest("/second", second.session_router());
  let server = tokio::spawn(async move {
    axum::serve(listener, app).await.expect("same host");
  });

  let mut first_peer = TestClient::connect_path(&addr, "/first/ws").await;
  let mut second_peer = TestClient::connect_path(&addr, "/second/ws").await;
  ready(&mut first_peer).await;
  ready(&mut second_peer).await;
  open_ready_channel_for_domain(&mut first_peer, 7, 0, EMBEDDED_TOPIC, FIRST_DOMAIN).await;
  open_ready_channel_for_domain(&mut second_peer, 7, 0, EMBEDDED_TOPIC, SECOND_DOMAIN).await;
  assert_eq!(next_status(&mut first_peer).await, "first-domain");
  assert_eq!(next_status(&mut second_peer).await, "second-domain");

  tokio::time::timeout(Duration::from_secs(10), first.shutdown())
    .await
    .expect("bounded first shutdown")
    .expect("join first context");
  tokio::time::timeout(Duration::from_secs(5), async {
    while first_peer.recv_raw().await.is_some() {}
  })
  .await
  .expect("first peer received connection close");
  let rejected = tokio_tungstenite::connect_async(format!("ws://{addr}/first/ws")).await;
  assert!(matches!(rejected, Err(tokio_tungstenite::tungstenite::Error::Http(response))
    if response.status() == 503));

  // A previously buffered sample cannot satisfy this assertion: the new value
  // is first published after the other real context finished shutting down.
  drop(second_talker);
  let _continued_talker = StatusTalker::start(SECOND_DOMAIN, "second-after-first-close");
  tokio::time::timeout(Duration::from_secs(15), async {
    loop {
      match next_status(&mut second_peer).await.as_str() {
        "second-domain" => {}
        "second-after-first-close" => break,
        other => panic!("unexpected status on second domain: {other}"),
      }
    }
  })
  .await
  .expect("same second session still receives live DDS data");
  second.shutdown().await.expect("join second context");
  server.abort();
}
