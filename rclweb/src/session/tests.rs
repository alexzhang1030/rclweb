//! Focused transition-matrix tests for the v0.1 session/channel state machine.

use super::{
  ChannelResult, ChannelState, FIELD_CHANNEL_ID, FIELD_CHANNEL_RESULT, FIELD_CORRELATION_ID,
  FIELD_OPERATION_KIND, OperationKind, Role, Session, SessionPhase,
};
use crate::protocol::bootstrap::{
  BootstrapErrorRecord, BootstrapRecord, BufferCapabilities, ClientHello, EffectiveLimits,
  RequestedLimits, ServerHello, TransportCapabilities,
};
use crate::protocol::cbor::CborValue;
use crate::protocol::control::{
  CONTROL_KIND_AUTHENTICATE, CONTROL_KIND_CHANNEL_READY, CONTROL_KIND_CLOSE_CHANNEL,
  CONTROL_KIND_ERROR, CONTROL_KIND_HEARTBEAT, CONTROL_KIND_OPEN_CHANNEL,
  CONTROL_KIND_SESSION_READY, CONTROL_KIND_SESSION_RESUME, CONTROL_KIND_SESSION_RESUME_RESULT,
  ControlMessage,
};
use crate::protocol::frame::{DecodedFrame, FramePayload, OPCODE_CONTROL_CBOR, OPCODE_ROS_SAMPLE};
use std::borrow::Cow;
use std::collections::BTreeMap;

fn transport() -> TransportCapabilities {
  TransportCapabilities { webtransport_http3: false, binary_wss: true, max_datagram_size: None }
}

fn buffer() -> BufferCapabilities {
  BufferCapabilities { transferable_arraybuffer: true, shared_arraybuffer: false }
}

fn client_hello() -> BootstrapRecord {
  BootstrapRecord::ClientHello(ClientHello {
    wire_versions: vec![0],
    transport_capabilities: transport(),
    buffer_capabilities: buffer(),
    requested_limits: RequestedLimits::default(),
    extension_capabilities: vec![],
  })
}

fn server_hello() -> BootstrapRecord {
  BootstrapRecord::ServerHello(ServerHello {
    selected_wire_version: 0,
    transport_capabilities: transport(),
    buffer_capabilities: buffer(),
    effective_limits: EffectiveLimits {
      max_channels: 64,
      max_session_bytes: 1_048_576,
      max_message_bytes: 1_048_576,
      max_control_payload_bytes: 65_536,
    },
    extension_capabilities: vec![],
  })
}

fn bootstrap_error() -> BootstrapRecord {
  BootstrapRecord::BootstrapError(BootstrapErrorRecord {
    code: 2,
    message: Some("denied".into()),
    detail: None,
  })
}

fn corr(n: u8) -> CborValue<'static> {
  CborValue::Bytes(Cow::Owned(vec![n; 16]))
}

fn control_frame(kind: u8, fields: BTreeMap<u64, CborValue<'static>>) -> DecodedFrame<'static> {
  let mut fields = fields;
  fields.insert(1, CborValue::Unsigned(u64::from(kind)));
  DecodedFrame {
    version: 0,
    opcode: OPCODE_CONTROL_CBOR,
    flags: 0,
    channel_id: 0,
    sequence: 0,
    source_time_ns: 0,
    payload_len: 0,
    extension_len: 0,
    priority: 0,
    clock_id: 0,
    extensions: vec![],
    payload: FramePayload::Control(ControlMessage { kind, fields }),
  }
}

fn authenticate(corr_byte: u8) -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(corr_byte));
  control_frame(CONTROL_KIND_AUTHENTICATE, fields)
}

fn session_ready(corr_byte: u8) -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(corr_byte));
  control_frame(CONTROL_KIND_SESSION_READY, fields)
}

fn heartbeat() -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(0));
  control_frame(CONTROL_KIND_HEARTBEAT, fields)
}

fn open_channel(id: u32, kind: OperationKind, corr_byte: u8) -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(corr_byte));
  fields.insert(FIELD_CHANNEL_ID, CborValue::Unsigned(u64::from(id)));
  fields.insert(FIELD_OPERATION_KIND, CborValue::Unsigned(u64::from(kind as u8)));
  control_frame(CONTROL_KIND_OPEN_CHANNEL, fields)
}

fn channel_ready(id: u32, result: ChannelResult, corr_byte: u8) -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(corr_byte));
  fields.insert(FIELD_CHANNEL_ID, CborValue::Unsigned(u64::from(id)));
  fields.insert(FIELD_CHANNEL_RESULT, CborValue::Unsigned(u64::from(result as u8)));
  control_frame(CONTROL_KIND_CHANNEL_READY, fields)
}

fn close_channel(id: u32) -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(0));
  fields.insert(FIELD_CHANNEL_ID, CborValue::Unsigned(u64::from(id)));
  control_frame(CONTROL_KIND_CLOSE_CHANNEL, fields)
}

fn ros_sample(channel_id: u32) -> DecodedFrame<'static> {
  DecodedFrame {
    version: 0,
    opcode: OPCODE_ROS_SAMPLE,
    flags: 0,
    channel_id,
    sequence: 1,
    source_time_ns: 0,
    payload_len: 0,
    extension_len: 0,
    priority: 2,
    clock_id: 0,
    extensions: vec![],
    payload: FramePayload::Application(&[]),
  }
}

fn error_session(corr_byte: u8) -> DecodedFrame<'static> {
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(corr_byte));
  // scope session = 0 at key 49 (1831) — SM does not require full CDDL fields.
  fields.insert(0x31, CborValue::Unsigned(0));
  fields.insert(0x30, CborValue::Unsigned(25));
  control_frame(CONTROL_KIND_ERROR, fields)
}

/// Drive ClientHello → ServerHello on a server session (ingest ClientHello, send ServerHello).
fn server_through_hello(server: &mut Session) {
  assert_eq!(server.phase(), SessionPhase::AwaitClientHello);
  server.ingest_bootstrap(&client_hello()).unwrap();
  assert_eq!(server.phase(), SessionPhase::AwaitServerHello);
  let fx = server.record_send_bootstrap(&server_hello()).unwrap();
  assert!(fx.entered_selected_plane);
  assert_eq!(server.phase(), SessionPhase::SelectedAwaitAuthenticate);
}

/// Drive ClientHello → ServerHello on a client session.
fn client_through_hello(client: &mut Session) {
  client.record_send_bootstrap(&client_hello()).unwrap();
  let fx = client.ingest_bootstrap(&server_hello()).unwrap();
  assert!(fx.entered_selected_plane);
  assert_eq!(client.phase(), SessionPhase::SelectedAwaitAuthenticate);
}

fn server_through_ready(server: &mut Session) {
  server_through_hello(server);
  server.ingest_frame(&authenticate(1)).unwrap();
  assert_eq!(server.phase(), SessionPhase::SelectedAwaitSessionReady);
  let fx = server.record_send_frame(&session_ready(1)).unwrap();
  assert!(fx.entered_ready);
  assert!(fx.auth_correlation_matched);
  assert_eq!(server.phase(), SessionPhase::Ready);
}

fn client_through_ready(client: &mut Session) {
  client_through_hello(client);
  client.record_send_frame(&authenticate(1)).unwrap();
  let fx = client.ingest_frame(&session_ready(1)).unwrap();
  assert!(fx.entered_ready);
  assert!(fx.auth_correlation_matched);
  assert_eq!(client.phase(), SessionPhase::Ready);
}

#[test]
fn happy_path_server_topic_subscribe() {
  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);

  let open = open_channel(1, OperationKind::TopicSubscribe, 2);
  let fx = s.ingest_frame(&open).unwrap();
  assert_eq!(fx.channel_opened, Some(1));
  assert_eq!(s.channel_state(1), ChannelState::Pending);

  let ready = channel_ready(1, ChannelResult::Allow, 2);
  let fx = s.record_send_frame(&ready).unwrap();
  assert!(fx.channel_correlation_matched);
  assert_eq!(s.channel_state(1), ChannelState::Active);

  // TOPIC_SUBSCRIBE: ROS_SAMPLE is server → client (local send).
  s.record_send_frame(&ros_sample(1)).unwrap();

  let fx = s.ingest_frame(&close_channel(1)).unwrap();
  assert_eq!(fx.channel_closed, Some(1));
  assert_eq!(s.channel_state(1), ChannelState::Closed);
}

#[test]
fn happy_path_client_topic_subscribe() {
  let mut c = Session::new(Role::Client);
  client_through_ready(&mut c);

  c.record_send_frame(&open_channel(1, OperationKind::TopicSubscribe, 2)).unwrap();
  assert_eq!(c.channel_state(1), ChannelState::Pending);

  let fx = c.ingest_frame(&channel_ready(1, ChannelResult::Allow, 2)).unwrap();
  assert!(fx.channel_correlation_matched);
  assert_eq!(c.channel_state(1), ChannelState::Active);

  // Receive sample from server.
  c.ingest_frame(&ros_sample(1)).unwrap();

  let fx = c.record_send_frame(&close_channel(1)).unwrap();
  assert_eq!(fx.channel_closed, Some(1));
  assert_eq!(c.channel_state(1), ChannelState::Closed);
}

#[test]
fn data_before_ready_session_not_ready() {
  let mut s = Session::new(Role::Server);
  server_through_hello(&mut s);
  let err = s.ingest_frame(&ros_sample(1)).unwrap_err();
  assert_eq!(err.code, 27);
  assert_eq!(err.name, "session_not_ready");
  assert_eq!(err.step, 17);
}

#[test]
fn open_channel_before_ready_session_not_ready() {
  let mut s = Session::new(Role::Server);
  server_through_hello(&mut s);
  let err = s.ingest_frame(&open_channel(1, OperationKind::TopicSubscribe, 1)).unwrap_err();
  assert_eq!(err.code, 27);
  assert_eq!(err.name, "session_not_ready");
}

#[test]
fn heartbeat_before_ready_rejected_after_ready_ok() {
  let mut s = Session::new(Role::Server);
  server_through_hello(&mut s);
  let err = s.ingest_frame(&heartbeat()).unwrap_err();
  assert_eq!(err.code, 27);

  s.ingest_frame(&authenticate(1)).unwrap();
  s.record_send_frame(&session_ready(1)).unwrap();
  let fx = s.ingest_frame(&heartbeat()).unwrap();
  assert!(fx.heartbeat);
}

#[test]
fn ros_sample_pending_protocol_violation_inactive_unknown_channel() {
  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);

  // Never opened → unknown_channel (step 20).
  let err = s.record_send_frame(&ros_sample(9)).unwrap_err();
  assert_eq!(err.code, 7);
  assert_eq!(err.name, "unknown_channel");
  assert_eq!(err.step, 20);

  s.ingest_frame(&open_channel(1, OperationKind::TopicSubscribe, 2)).unwrap();
  // Pending → protocol_violation step 19.
  let err = s.record_send_frame(&ros_sample(1)).unwrap_err();
  assert_eq!(err.code, 25);
  assert_eq!(err.step, 19);
  assert_eq!(err.reason, "data_on_pending_channel");

  // Fail the channel.
  s.record_send_frame(&channel_ready(1, ChannelResult::Deny, 2)).unwrap();
  assert_eq!(s.channel_state(1), ChannelState::Failed);
  let err = s.record_send_frame(&ros_sample(1)).unwrap_err();
  assert_eq!(err.code, 7);

  // Open another, activate, close, then data → unknown_channel.
  s.ingest_frame(&open_channel(2, OperationKind::TopicSubscribe, 3)).unwrap();
  s.record_send_frame(&channel_ready(2, ChannelResult::Allow, 3)).unwrap();
  s.ingest_frame(&close_channel(2)).unwrap();
  let err = s.record_send_frame(&ros_sample(2)).unwrap_err();
  assert_eq!(err.code, 7);
}

#[test]
fn ros_sample_wrong_direction_on_topic_subscribe() {
  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  s.ingest_frame(&open_channel(1, OperationKind::TopicSubscribe, 2)).unwrap();
  s.record_send_frame(&channel_ready(1, ChannelResult::Allow, 2)).unwrap();
  // Ingest from client (peer) on TOPIC_SUBSCRIBE → wrong direction.
  let err = s.ingest_frame(&ros_sample(1)).unwrap_err();
  assert_eq!(err.code, 25);
  assert_eq!(err.step, 22);
  assert_eq!(err.reason, "ros_sample_wrong_direction");
}

#[test]
fn bootstrap_error_terminates_without_selected_plane() {
  let mut s = Session::new(Role::Server);
  s.ingest_bootstrap(&client_hello()).unwrap();
  let fx = s.record_send_bootstrap(&bootstrap_error()).unwrap();
  assert!(fx.bootstrap_failed);
  assert_eq!(s.phase(), SessionPhase::BootstrapFailed);
  assert!(!s.phase().in_selected_plane());
  let err = s.ingest_frame(&authenticate(1)).unwrap_err();
  assert_eq!(err.name, "protocol_violation");
}

#[test]
fn double_client_hello_and_wrong_bootstrap_order() {
  let mut s = Session::new(Role::Server);
  s.ingest_bootstrap(&client_hello()).unwrap();
  let err = s.ingest_bootstrap(&client_hello()).unwrap_err();
  assert_eq!(err.code, 25);
  assert_eq!(err.reason, "duplicate_or_late_client_hello");

  let mut s2 = Session::new(Role::Server);
  let err = s2.ingest_bootstrap(&server_hello()).unwrap_err();
  // ServerHello from peer (client) is wrong direction for ingest on server...
  // ingest uses peer as sender: Server.peer() = Client sending ServerHello → wrong direction.
  assert_eq!(err.reason, "wrong_bootstrap_direction");

  let mut s3 = Session::new(Role::Server);
  let err = s3.record_send_bootstrap(&server_hello()).unwrap_err();
  assert_eq!(err.reason, "server_hello_out_of_order");
}

#[test]
fn channel_id_reuse_after_open_channel() {
  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  s.ingest_frame(&open_channel(1, OperationKind::TopicSubscribe, 2)).unwrap();
  let err = s.ingest_frame(&open_channel(1, OperationKind::TopicPublish, 3)).unwrap_err();
  assert_eq!(err.reason, "channel_id_reuse");
  assert_eq!(err.code, 25);
}

#[test]
fn authenticate_after_ready_and_session_ready_before_auth() {
  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  let err = s.ingest_frame(&authenticate(9)).unwrap_err();
  assert_eq!(err.reason, "authenticate_out_of_order");

  let mut s2 = Session::new(Role::Server);
  server_through_hello(&mut s2);
  let err = s2.record_send_frame(&session_ready(1)).unwrap_err();
  assert_eq!(err.reason, "session_ready_out_of_order");
}

#[test]
fn topic_publish_accepts_client_to_server_sample() {
  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  s.ingest_frame(&open_channel(1, OperationKind::TopicPublish, 2)).unwrap();
  s.record_send_frame(&channel_ready(1, ChannelResult::Limited, 2)).unwrap();
  s.ingest_frame(&ros_sample(1)).unwrap();
  let err = s.record_send_frame(&ros_sample(1)).unwrap_err();
  assert_eq!(err.reason, "ros_sample_wrong_direction");
}

#[test]
fn auth_error_fails_session_with_correlation() {
  let mut s = Session::new(Role::Server);
  server_through_hello(&mut s);
  s.ingest_frame(&authenticate(4)).unwrap();
  let fx = s.record_send_frame(&error_session(4)).unwrap();
  assert!(fx.session_error);
  assert!(fx.auth_correlation_matched);
  assert_eq!(s.phase(), SessionPhase::Failed);
}

fn service_request(channel_id: u32, opid: [u8; 16]) -> DecodedFrame<'static> {
  use crate::protocol::extension::{OPERATION_ID_EXTENSION_TYPE, R2wpExtension};
  use crate::protocol::frame::{FLAG_ROS_RELIABLE, OPCODE_SERVICE_REQUEST};
  // Leak the opid so DecodedFrame can borrow a 'static slice for the extension value.
  let leaked: &'static [u8; 16] = Box::leak(Box::new(opid));
  DecodedFrame {
    version: 0,
    opcode: OPCODE_SERVICE_REQUEST,
    flags: FLAG_ROS_RELIABLE,
    channel_id,
    sequence: 1,
    source_time_ns: 0,
    payload_len: 0,
    extension_len: 20,
    priority: 2,
    clock_id: 0,
    extensions: vec![R2wpExtension {
      type_id: OPERATION_ID_EXTENSION_TYPE,
      critical: true,
      value: leaked,
    }],
    payload: FramePayload::Application(&[]),
  }
}

fn graph_snapshot(generation: u64) -> DecodedFrame<'static> {
  use super::FIELD_GRAPH_GENERATION;
  use crate::protocol::control::CONTROL_KIND_GRAPH_SNAPSHOT;
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(0));
  fields.insert(FIELD_GRAPH_GENERATION, CborValue::Unsigned(generation));
  control_frame(CONTROL_KIND_GRAPH_SNAPSHOT, fields)
}

fn graph_delta(base: u64, generation: u64) -> DecodedFrame<'static> {
  use super::{FIELD_BASE_GENERATION, FIELD_GRAPH_GENERATION};
  use crate::protocol::control::CONTROL_KIND_GRAPH_DELTA;
  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(0));
  fields.insert(FIELD_BASE_GENERATION, CborValue::Unsigned(base));
  fields.insert(FIELD_GRAPH_GENERATION, CborValue::Unsigned(generation));
  control_frame(CONTROL_KIND_GRAPH_DELTA, fields)
}

#[test]
fn service_client_request_response_direction() {
  use crate::protocol::extension::{OPERATION_ID_EXTENSION_TYPE, R2wpExtension};
  use crate::protocol::frame::{FLAG_ROS_RELIABLE, OPCODE_SERVICE_RESPONSE};

  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  s.ingest_frame(&open_channel(1, OperationKind::ServiceClient, 2)).unwrap();
  s.record_send_frame(&channel_ready(1, ChannelResult::Allow, 2)).unwrap();

  let opid = [7u8; 16];
  s.ingest_frame(&service_request(1, opid)).unwrap();

  let leaked: &'static [u8; 16] = Box::leak(Box::new(opid));
  let response = DecodedFrame {
    version: 0,
    opcode: OPCODE_SERVICE_RESPONSE,
    flags: FLAG_ROS_RELIABLE,
    channel_id: 1,
    sequence: 1,
    source_time_ns: 0,
    payload_len: 0,
    extension_len: 20,
    priority: 2,
    clock_id: 0,
    extensions: vec![R2wpExtension {
      type_id: OPERATION_ID_EXTENSION_TYPE,
      critical: true,
      value: leaked,
    }],
    payload: FramePayload::Application(&[]),
  };
  s.record_send_frame(&response).unwrap();

  // Wrong direction: server must not send SERVICE_REQUEST on SERVICE_CLIENT.
  let err = s.record_send_frame(&service_request(1, [8u8; 16])).unwrap_err();
  assert_eq!(err.reason, "service_action_wrong_direction");
}

#[test]
fn service_request_requires_operation_id() {
  use crate::protocol::frame::{FLAG_ROS_RELIABLE, OPCODE_SERVICE_REQUEST};

  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  s.ingest_frame(&open_channel(1, OperationKind::ServiceClient, 2)).unwrap();
  s.record_send_frame(&channel_ready(1, ChannelResult::Allow, 2)).unwrap();
  let bare = DecodedFrame {
    version: 0,
    opcode: OPCODE_SERVICE_REQUEST,
    flags: FLAG_ROS_RELIABLE,
    channel_id: 1,
    sequence: 1,
    source_time_ns: 0,
    payload_len: 0,
    extension_len: 0,
    priority: 2,
    clock_id: 0,
    extensions: vec![],
    payload: FramePayload::Application(&[]),
  };
  let err = s.ingest_frame(&bare).unwrap_err();
  assert_eq!(err.reason, "missing_operation_id");
}

#[test]
fn graph_snapshot_then_delta() {
  let mut c = Session::new(Role::Client);
  client_through_ready(&mut c);
  let fx = c.ingest_frame(&graph_snapshot(1)).unwrap();
  assert_eq!(fx.graph_snapshot, Some(1));
  assert_eq!(c.graph_generation(), Some(1));

  let fx = c.ingest_frame(&graph_delta(1, 2)).unwrap();
  assert_eq!(fx.graph_delta, Some(2));
  assert_eq!(c.graph_generation(), Some(2));

  let err = c.ingest_frame(&graph_delta(1, 2)).unwrap_err();
  assert_eq!(err.reason, "graph_delta_base_mismatch");
}

#[test]
fn operation_scoped_error_cancels_without_failing_session() {
  use super::FIELD_ERROR_SCOPE;

  let mut s = Session::new(Role::Server);
  server_through_ready(&mut s);
  s.ingest_frame(&open_channel(1, OperationKind::ServiceClient, 2)).unwrap();
  s.record_send_frame(&channel_ready(1, ChannelResult::Allow, 2)).unwrap();

  let mut fields = BTreeMap::new();
  fields.insert(FIELD_CORRELATION_ID, corr(0));
  fields.insert(FIELD_CHANNEL_ID, CborValue::Unsigned(1));
  fields.insert(FIELD_ERROR_SCOPE, CborValue::Unsigned(2)); // operation
  fields.insert(48, CborValue::Unsigned(15)); // cancelled
  let err_frame = control_frame(CONTROL_KIND_ERROR, fields);
  let fx = s.record_send_frame(&err_frame).unwrap();
  assert_eq!(fx.operation_cancelled, Some(1));
  assert!(!fx.session_error);
  assert_eq!(s.phase(), SessionPhase::Ready);
  assert_eq!(s.channel_state(1), ChannelState::Active);
}

fn through_resume_hello(role: Role, offer: bool, select: bool) -> Session {
  let mut session = Session::new(role);
  let BootstrapRecord::ClientHello(mut request) = client_hello() else { unreachable!() };
  let BootstrapRecord::ServerHello(mut response) = server_hello() else { unreachable!() };
  if offer {
    request.extension_capabilities.push(1);
  }
  if select {
    response.extension_capabilities.push(1);
  }
  let request = BootstrapRecord::ClientHello(request);
  let response = BootstrapRecord::ServerHello(response);
  match role {
    Role::Server => {
      session.ingest_bootstrap(&request).unwrap();
      session.record_send_bootstrap(&response).unwrap();
    }
    Role::Client => {
      session.record_send_bootstrap(&request).unwrap();
      session.ingest_bootstrap(&response).unwrap();
    }
  }
  session
}

fn resume(corr_byte: u8) -> DecodedFrame<'static> {
  control_frame(CONTROL_KIND_SESSION_RESUME, BTreeMap::from([(2, corr(corr_byte))]))
}

fn resume_result(corr_byte: u8, accepted: bool) -> DecodedFrame<'static> {
  control_frame(
    CONTROL_KIND_SESSION_RESUME_RESULT,
    BTreeMap::from([
      (2, corr(corr_byte)),
      (46, CborValue::Bool(accepted)),
      (47, CborValue::Array(vec![])),
    ]),
  )
}

#[test]
fn resume_requires_mutual_capability_and_exclusive_entry() {
  for (offered, selected) in [(false, false), (true, false), (false, true)] {
    let mut server = through_resume_hello(Role::Server, offered, selected);
    assert!(server.ingest_frame(&resume(7)).is_err());
    assert_eq!(server.phase(), SessionPhase::SelectedAwaitAuthenticate);
  }

  let mut server = through_resume_hello(Role::Server, true, true);
  server.ingest_frame(&authenticate(5)).unwrap();
  assert!(server.ingest_frame(&resume(7)).is_err());
  assert!(server.record_send_frame(&resume_result(5, true)).is_err());
  server.record_send_frame(&session_ready(5)).unwrap();
  assert!(server.ingest_frame(&resume(7)).is_err());
}

#[test]
fn resume_result_is_strictly_correlated_and_gates_ready_for_both_roles() {
  let mut server = through_resume_hello(Role::Server, true, true);
  let mut client = through_resume_hello(Role::Client, true, true);
  let request = resume(7);
  assert!(client.ingest_frame(&resume_result(7, true)).is_err());
  assert!(client.record_send_frame(&request).unwrap().resume_requested);
  assert!(server.ingest_frame(&request).unwrap().resume_requested);
  assert!(server.ingest_frame(&resume(7)).is_err());
  assert!(server.ingest_frame(&authenticate(7)).is_err());
  assert!(server.ingest_frame(&heartbeat()).is_err());
  assert!(server.record_send_frame(&session_ready(7)).is_err());
  assert!(server.record_send_frame(&resume_result(8, true)).is_err());
  assert!(client.ingest_frame(&resume_result(8, true)).is_err());
  assert_eq!(server.phase(), SessionPhase::SelectedAwaitResumeResult);
  assert_eq!(client.phase(), SessionPhase::SelectedAwaitResumeResult);
  let mut prior_server = Session::new(Role::Server);
  let mut prior_client = Session::new(Role::Client);
  server_through_ready(&mut prior_server);
  client_through_ready(&mut prior_client);
  let accepted = resume_result(7, true);
  assert!(server.record_send_frame(&accepted).is_err(), "cannot attach without prior ledger");
  server.prepare_resume_from(&prior_server).unwrap();
  client.prepare_resume_from(&prior_client).unwrap();
  assert_eq!(server.record_send_frame(&accepted).unwrap().resume_accepted, Some(true));
  assert!(client.ingest_frame(&accepted).unwrap().entered_ready);
  assert_eq!(server.phase(), SessionPhase::Ready);
  assert_eq!(client.phase(), SessionPhase::Ready);
  assert!(client.ingest_frame(&accepted).is_err());
}

#[test]
fn rejected_resume_is_terminal_and_cannot_authenticate_in_place() {
  for result in [resume_result(7, false), error_session(7)] {
    let mut server = through_resume_hello(Role::Server, true, true);
    server.ingest_frame(&resume(7)).unwrap();
    assert!(server.record_send_frame(&error_session(8)).is_err());
    let effects = server.record_send_frame(&result).unwrap();
    assert_eq!(effects.resume_accepted, Some(false));
    assert!(effects.session_error);
    assert!(!effects.entered_ready);
    assert_eq!(server.phase(), SessionPhase::Failed);
    assert!(server.ingest_frame(&authenticate(7)).is_err());
  }
}

#[test]
fn resume_reactivates_only_prior_live_subscriptions_and_keeps_consumed_ids() {
  let mut old = Session::new(Role::Server);
  server_through_ready(&mut old);
  for (id, kind) in [
    (4, OperationKind::TopicSubscribe),
    (5, OperationKind::TopicPublish),
    (6, OperationKind::TopicSubscribe),
  ] {
    old.ingest_frame(&open_channel(id, kind, 2)).unwrap();
    old.record_send_frame(&channel_ready(id, ChannelResult::Allow, 2)).unwrap();
  }
  old.ingest_frame(&close_channel(6)).unwrap();
  let mut next = through_resume_hello(Role::Server, true, true);
  next.ingest_frame(&resume(7)).unwrap();
  next.prepare_resume_from(&old).unwrap();
  let result = |ids: &[u32]| {
    control_frame(
      CONTROL_KIND_SESSION_RESUME_RESULT,
      BTreeMap::from([
        (2, corr(7)),
        (46, CborValue::Bool(true)),
        (
          47,
          CborValue::Array(
            ids
              .iter()
              .map(|&id| {
                CborValue::Map(vec![
                  (1, CborValue::Unsigned(u64::from(id))),
                  (2, CborValue::Unsigned(0)),
                  (3, CborValue::Unsigned(0)),
                ])
              })
              .collect(),
          ),
        ),
      ]),
    )
  };
  for bad in [&[5][..], &[6][..], &[99][..], &[4, 4][..]] {
    assert!(next.record_send_frame(&result(bad)).is_err());
    assert_eq!(next.phase(), SessionPhase::SelectedAwaitResumeResult);
  }
  next.record_send_frame(&result(&[4])).unwrap();
  assert_eq!(next.channel_state(4), ChannelState::Active);
  assert_eq!(next.channel_state(5), ChannelState::Closed);
  assert_eq!(next.channel_state(6), ChannelState::Closed);
  assert!(next.ingest_frame(&open_channel(5, OperationKind::TopicPublish, 1)).is_err());
  assert!(next.record_send_frame(&ros_sample(4)).is_ok());
  assert!(next.record_send_frame(&ros_sample(6)).is_err());
}
