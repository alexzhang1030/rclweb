mod common;

use common::{TestClient, corr, start_gateway_with_config};
use rclweb::{BootstrapRecord, CborValue, FramePayload, Session, parse_frame};
use rclwebd::{AuthMode, GatewayConfig, OidcSettings, mint_hs256_token};
use std::{borrow::Cow, collections::BTreeMap, time::Duration};

const ISSUER: &str = "https://issuer.test";
const AUDIENCE: &str = "rclwebd";
const FIXTURE_KEY: &[u8] = b"local reconnect test signing material";
const CHANNEL: u32 = 7;
const RETAINED: u16 = rclweb::protocol::frame::FLAG_RETAINED;

struct Prior {
  id: Vec<u8>,
  capabilities: CborValue<'static>,
  generation: u64,
  session: Session,
}

fn config(auth_mode: AuthMode, offer_subscription_resume: bool) -> GatewayConfig {
  GatewayConfig {
    gateway_instance_id: "gw-resume-test".into(),
    auth_mode,
    oidc: Some(OidcSettings {
      issuer: ISSUER.into(),
      audience: AUDIENCE.into(),
      hs_secret: Some(FIXTURE_KEY.to_vec()),
      jwks: None,
    }),
    offer_subscription_resume,
    ..Default::default()
  }
}

fn owned(v: &CborValue<'_>) -> CborValue<'static> {
  match v {
    CborValue::Text(value) => CborValue::Text(Cow::Owned(value.to_string())),
    CborValue::Bytes(value) => CborValue::Bytes(Cow::Owned(value.to_vec())),
    CborValue::Array(items) => CborValue::Array(items.iter().map(owned).collect()),
    CborValue::Map(items) => CborValue::Map(items.iter().map(|(k, v)| (*k, owned(v))).collect()),
    CborValue::Bool(value) => CborValue::Bool(*value),
    CborValue::Unsigned(value) => CborValue::Unsigned(*value),
    CborValue::Negative(value) => CborValue::Negative(*value),
    CborValue::Null => CborValue::Null,
  }
}

fn control(bytes: &[u8]) -> (u8, BTreeMap<u64, CborValue<'_>>) {
  let frame = parse_frame(bytes, None).unwrap();
  let FramePayload::Control(msg) = frame.payload else { panic!("control expected") };
  (msg.kind, msg.fields)
}

async fn offered(addr: &str) -> TestClient {
  let mut client = TestClient::connect(addr).await;
  let mut hello = TestClient::default_hello();
  hello.extension_capabilities.push(1);
  let BootstrapRecord::ServerHello(hello) = client.bootstrap(&hello).await else {
    panic!("selected gateway expected");
  };
  assert!(hello.extension_capabilities.contains(&1));
  client
}

async fn start_subscription(addr: &str, jwt: &str) -> (TestClient, Prior) {
  let mut client = offered(addr).await;
  client.send_control(&TestClient::authenticate_msg_with(&corr(1), "token", jwt.as_bytes())).await;
  let (bytes, result) = client.recv_ingested().await.unwrap();
  assert!(result.entered_ready);
  let (_, fields) = control(&bytes);
  let CborValue::Bytes(id) = fields.get(&53).unwrap() else { panic!("session id") };
  let id = id.to_vec();
  let capabilities = owned(fields.get(&54).unwrap());
  let (_, result) = client.recv_ingested().await.unwrap();
  assert!(result.graph_snapshot.is_some());

  // Requests with side effects are explicitly refused on the opt-in transport.
  client
    .send_control(&TestClient::open_topic_msg(
      &corr(2),
      8,
      1,
      "/no_publish",
      "std_msgs/msg/String",
      1,
    ))
    .await;
  let (bytes, effects) = client.recv_ingested().await.unwrap();
  assert_eq!(effects.channel_failed, Some(8), "{:?}", control(&bytes).0);

  let CborValue::Map(mut open) =
    TestClient::open_topic_msg(&corr(3), CHANNEL, 0, "/status", "std_msgs/msg/String", 1)
  else {
    panic!("open request")
  };
  let Some((_, CborValue::Map(qos))) = open.iter_mut().find(|(key, _)| *key == 11) else {
    panic!("topic qos");
  };
  qos.iter_mut().find(|(key, _)| *key == 2).unwrap().1 = CborValue::Unsigned(1);
  client.send_control(&CborValue::Map(open)).await;
  let (_, result) = client.recv_ingested().await.unwrap();
  assert_eq!(result.channel_failed, None);
  let (_, result) = client.recv_ingested().await.unwrap();
  let generation = result.graph_delta.expect("graph delta");
  let session = client.session.clone();
  (client, Prior { id, capabilities, generation, session })
}

async fn attempt(
  addr: &str,
  prior: &Prior,
  token: &str,
  cursor: Option<u64>,
) -> (TestClient, bool, Option<String>) {
  let mut client = offered(addr).await;
  let msg = CborValue::Map(vec![
    (1, CborValue::Unsigned(13)),
    (2, CborValue::Bytes(Cow::Owned(corr(4).to_vec()))),
    (6, CborValue::Unsigned(0)),
    (7, CborValue::Text("gw-resume-test".into())),
    (8, CborValue::Text("J-FT".into())),
    (13, CborValue::Text("r1-dev".into())),
    (14, CborValue::Unsigned(prior.generation)),
    (16, CborValue::Text("token".into())),
    (17, CborValue::Bytes(Cow::Borrowed(token.as_bytes()))),
    (42, CborValue::Bytes(Cow::Borrowed(&prior.id))),
    (43, CborValue::Unsigned(0)),
    (44, prior.capabilities.clone()),
    (
      45,
      CborValue::Array(
        cursor
          .into_iter()
          .map(|seq| {
            CborValue::Map(vec![
              (1, CborValue::Unsigned(u64::from(CHANNEL))),
              (2, CborValue::Unsigned(seq)),
            ])
          })
          .collect(),
      ),
    ),
  ]);
  client.send_control(&msg).await;
  client.session.prepare_resume_from(&prior.session).unwrap();
  let (bytes, effects) = client.recv_ingested().await.unwrap();
  let (kind, fields) = control(&bytes);
  assert_eq!(kind, 14);
  let reason = fields.get(&15).and_then(|body| match body {
    CborValue::Map(values) => values.iter().find_map(|(key, value)| match (*key, value) {
      (51, CborValue::Text(text)) => Some(text.to_string()),
      _ => None,
    }),
    _ => None,
  });
  (client, effects.entered_ready, reason)
}

async fn assert_sample(client: &mut TestClient, sequence: u64, payload: &[u8], retained: bool) {
  let (bytes, _) = client.recv_ingested().await.unwrap();
  let sample = parse_frame(&bytes, None).unwrap();
  assert_eq!(sample.channel_id, CHANNEL);
  assert_eq!(sample.sequence, sequence);
  assert_eq!(sample.flags & RETAINED != 0, retained);
  assert!(matches!(sample.payload, FramePayload::Application(actual) if actual == payload));
}

#[tokio::test]
async fn same_subscription_resumes_once_and_replays_only_missing_sequences() {
  let (addr, backend) = start_gateway_with_config(config(AuthMode::Oidc, true)).await;
  let alice = mint_hs256_token(FIXTURE_KEY, ISSUER, AUDIENCE, "alice");
  let bob = mint_hs256_token(FIXTURE_KEY, ISSUER, AUDIENCE, "bob");
  let (mut client, prior) = start_subscription(&addr, &alice).await;
  assert_eq!(backend.created.lock().unwrap().len(), 1);
  assert!(backend.emit(1, b"known"));
  assert_sample(&mut client, 0, b"known", false).await;

  let (mut concurrent, accepted, _) = attempt(&addr, &prior, &alice, Some(0)).await;
  assert!(!accepted, "cannot steal an already attached session");
  concurrent.expect_closed().await;

  drop(client);
  tokio::time::sleep(Duration::from_millis(150)).await;
  assert!(backend.emit(1, b"first retained"));
  assert!(backend.emit(1, b"second retained"));
  let (mut wrong, accepted, _) = attempt(&addr, &prior, &bob, Some(0)).await;
  assert!(!accepted, "different subject cannot obtain retained bytes");
  wrong.expect_closed().await;

  let (mut resumed, accepted, reason) = attempt(&addr, &prior, &alice, Some(0)).await;
  assert!(accepted, "{reason:?}");
  assert_sample(&mut resumed, 1, b"first retained", true).await;
  assert_sample(&mut resumed, 2, b"second retained", true).await;
  assert!(backend.emit(1, b"live"));
  assert_sample(&mut resumed, 3, b"live", false).await;
  assert_eq!(backend.created.lock().unwrap().len(), 1, "same native subscription");
  assert!(backend.published.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retention_overflow_is_an_explicit_gap_not_a_successful_replay() {
  let (addr, backend) = start_gateway_with_config(config(AuthMode::Oidc, true)).await;
  let alice = mint_hs256_token(FIXTURE_KEY, ISSUER, AUDIENCE, "alice");
  let (mut client, prior) = start_subscription(&addr, &alice).await;
  assert!(backend.emit(1, b"known"));
  assert_sample(&mut client, 0, b"known", false).await;
  drop(client);
  tokio::time::sleep(Duration::from_millis(150)).await;
  // Two frames exceed the 256 KiB total, but each ingress write fits.
  let chunk = vec![3; 140 * 1024];
  assert!(backend.emit(1, &chunk));
  assert!(backend.emit(1, &chunk));
  let (mut resumed, accepted, reason) = attempt(&addr, &prior, &alice, Some(0)).await;
  assert!(!accepted);
  assert_eq!(reason.as_deref(), Some("resume_gap_or_expired"));
  resumed.expect_closed().await;
}

#[tokio::test]
async fn capability_is_absent_for_legacy_or_anonymous_configuration() {
  for (mode, offered) in [(AuthMode::Oidc, false), (AuthMode::Off, true)] {
    let (addr, _backend) = start_gateway_with_config(config(mode, offered)).await;
    let mut client = TestClient::connect(&addr).await;
    let mut hello = TestClient::default_hello();
    hello.extension_capabilities.push(1);
    let BootstrapRecord::ServerHello(hello) = client.bootstrap(&hello).await else {
      panic!("selected gateway expected");
    };
    assert!(!hello.extension_capabilities.contains(&1));
  }
}

#[tokio::test]
async fn unverified_rows_keep_ordinary_authenticated_sessions() {
  use rclweb::schema_identity_for_type;
  use rclwebd::{
    SUPPORT_ROW_H_CY, SUPPORT_ROW_H_FT, SUPPORT_ROW_H_ZN, SUPPORT_ROW_J_CY, SUPPORT_ROW_J_ZN,
  };

  let jwt = mint_hs256_token(FIXTURE_KEY, ISSUER, AUDIENCE, "alice");
  let type_name = "rclweb_cdr_interfaces/msg/PrimitiveScalars";
  for row in
    [SUPPORT_ROW_H_FT, SUPPORT_ROW_H_CY, SUPPORT_ROW_H_ZN, SUPPORT_ROW_J_CY, SUPPORT_ROW_J_ZN]
  {
    let mut config = config(AuthMode::Oidc, true);
    config.support_row = row;
    let (addr, backend) = start_gateway_with_config(config).await;
    let mut client = TestClient::connect(&addr).await;
    let mut hello = TestClient::default_hello();
    hello.extension_capabilities.push(1);
    let BootstrapRecord::ServerHello(hello) = client.bootstrap(&hello).await else {
      panic!("selected gateway expected for {}", row.id);
    };
    assert!(!hello.extension_capabilities.contains(&1), "{}", row.id);
    client
      .send_control(&TestClient::authenticate_msg_with(&corr(1), "token", jwt.as_bytes()))
      .await;
    let (bytes, result) = client.recv_ingested().await.unwrap();
    assert!(result.entered_ready, "{}", row.id);
    assert_eq!(control(&bytes).1.get(&8), Some(&CborValue::Text(row.id.into())));
    let (_, result) = client.recv_ingested().await.unwrap();
    assert!(result.graph_snapshot.is_some());

    let (scheme, value) =
      schema_identity_for_type(type_name, row.schema_scheme()).unwrap().unwrap();
    client
      .send_control(&TestClient::open_topic_msg_on_row(
        &corr(2),
        8,
        1,
        "/ordinary_publish",
        type_name,
        1,
        0,
        row.id,
        &scheme,
        &value,
      ))
      .await;
    let (_, effects) = client.recv_ingested().await.unwrap();
    assert_eq!(effects.channel_failed, None, "{}", row.id);
    assert_eq!(client.session.channel_state(8), rclweb::ChannelState::Active, "{}", row.id);
    assert_eq!(backend.created.lock().unwrap()[0].topic, "/ordinary_publish");
  }
}

#[cfg(feature = "ros")]
#[tokio::test]
#[ignore = "requires a sourced ROS 2 Jazzy/Fast DDS environment"]
async fn real_jazzy_dds_subscription_survives_transport_loss() {
  use rclweb::{CdrEndian, CdrWriter};
  use rclwebd::{ChannelSpec, RosBackend, qos::EffectiveQos, ros::RclBackend};
  use std::sync::Arc;

  let topic = "/status";
  let gateway = Arc::new(RclBackend::spawn(0).unwrap());
  let peer = RclBackend::spawn(0).unwrap();
  let qos = EffectiveQos {
    reliable: true,
    transient_local: true,
    keep_all: false,
    depth: 5,
    manual_by_topic: false,
  };
  let publisher = peer
    .create_publisher(&ChannelSpec {
      channel_id: 1,
      topic: topic.into(),
      type_name: "std_msgs/msg/String".into(),
      qos,
    })
    .await
    .unwrap();
  let found = tokio::time::timeout(Duration::from_secs(5), async {
    loop {
      if gateway.graph_view().await.unwrap().endpoints.iter().any(|e| e.name == topic) {
        break;
      }
      tokio::time::sleep(Duration::from_millis(50)).await;
    }
  })
  .await;
  assert!(found.is_ok(), "native DDS publisher discovery");
  let config = Arc::new(config(AuthMode::Oidc, true));
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = listener.local_addr().unwrap().to_string();
  let server = tokio::spawn(async move { rclwebd::serve(listener, config, gateway).await });

  let token = mint_hs256_token(FIXTURE_KEY, ISSUER, AUDIENCE, "fixture");
  let (mut client, prior) = start_subscription(&addr, &token).await;
  let serialize = |value: &str| {
    let mut writer = CdrWriter::new_default(CdrEndian::Little).unwrap();
    writer.write_string(value, None).unwrap();
    bytes::Bytes::from(writer.to_bytes())
  };
  let send = |value: &'static str| {
    let bytes = serialize(value);
    let expected = bytes.clone();
    let peer = &peer;
    async move {
      peer.publish(publisher, bytes).await.unwrap();
      expected
    }
  };
  let baseline = send("before").await;
  assert_sample(&mut client, 0, &baseline, false).await;
  drop(client);
  tokio::time::sleep(Duration::from_millis(150)).await;
  let retained = send("during disconnect").await;
  tokio::time::sleep(Duration::from_millis(150)).await;
  let (mut resumed, accepted, reason) = attempt(&addr, &prior, &token, Some(0)).await;
  assert!(accepted, "{reason:?}");
  assert_sample(&mut resumed, 1, &retained, true).await;
  let live = send("after resume").await;
  assert_sample(&mut resumed, 2, &live, false).await;
  peer.destroy(publisher).await;
  server.abort();
}

#[cfg(feature = "ros")]
#[tokio::test]
#[ignore = "requires Jazzy/Fast DDS, Chromium and a built subscription-resume bundle"]
async fn chromium_sdk_resumes_the_matching_native_subscription() {
  use axum::{
    Router,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
  };
  use rclweb::{CdrEndian, CdrWriter};
  use rclwebd::{ChannelSpec, OpsState, RosBackend, qos::EffectiveQos, ros::RclBackend};
  use std::{path::PathBuf, sync::Arc};

  let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
  let bundle =
    std::fs::read(std::env::var_os("RCLWEB_RESUME_BROWSER_BUNDLE").expect("JS bundle path"))
      .unwrap();
  let wasm = std::fs::read(root.join("typescript/wasm/rclweb.wasm")).unwrap();
  let gateway = Arc::new(RclBackend::spawn(0).unwrap());
  let peer = Arc::new(RclBackend::spawn(0).unwrap());
  let publisher = peer
    .create_publisher(&ChannelSpec {
      channel_id: 1,
      topic: "/status".into(),
      type_name: "std_msgs/msg/String".into(),
      qos: EffectiveQos {
        reliable: true,
        transient_local: true,
        keep_all: false,
        depth: 5,
        manual_by_topic: false,
      },
    })
    .await
    .unwrap();
  tokio::time::timeout(Duration::from_secs(5), async {
    loop {
      if gateway.graph_view().await.unwrap().endpoints.iter().any(|e| e.name == "/status") {
        break;
      }
      tokio::time::sleep(Duration::from_millis(50)).await;
    }
  })
  .await
  .expect("native DDS publisher discovery");
  let test_routes = Router::new()
    .route("/", get(|| async { axum::response::Html(
      "<div id='state'></div><div id='value'></div><div id='count'>0</div><script type='module' src='/fixture.js'></script>"
    ) }))
    .route("/fixture.js", get(move || async move {
      ([(header::CONTENT_TYPE, "text/javascript")], bundle).into_response()
    }))
    .route("/rclweb.wasm", get(move || async move {
      ([(header::CONTENT_TYPE, "application/wasm")], wasm).into_response()
    }))
    .route("/fixture-token", get(|| async {
      ([(header::CACHE_CONTROL, "no-store")], mint_hs256_token(FIXTURE_KEY, ISSUER, AUDIENCE, "browser-fixture"))
    }))
    .route("/fixture-publish/{value}", post({
      let peer = peer.clone();
      move |axum::extract::Path(value): axum::extract::Path<String>| {
        let peer = peer.clone();
        async move {
          if !matches!(value.as_str(), "before" | "during" | "after") {
            return StatusCode::BAD_REQUEST;
          }
          let mut writer = CdrWriter::new_default(CdrEndian::Little).unwrap();
          writer.write_string(&value, None).unwrap();
          peer.publish(publisher, bytes::Bytes::from(writer.to_bytes())).await.unwrap();
          StatusCode::NO_CONTENT
        }
      }
    }));
  let config = Arc::new(config(AuthMode::Oidc, true));
  let routes =
    rclwebd::session_router(config, gateway, Arc::new(OpsState::default())).merge(test_routes);
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = listener.local_addr().unwrap().to_string();
  let server = tokio::spawn(async move { axum::serve(listener, routes).await });
  let bun = std::env::var_os("BUN_BIN").unwrap_or_else(|| "bun".into());
  let result = tokio::task::spawn_blocking(move || {
    std::process::Command::new(bun)
      .arg(root.join("examples/status-monitor/smoke.ts"))
      .arg(format!("http://{addr}/"))
      .arg("--subscription-resume")
      .status()
      .unwrap()
  })
  .await
  .unwrap();
  peer.destroy(publisher).await;
  server.abort();
  assert!(result.success(), "Chromium SDK reconnect fixture");
}
