//! Per-connection R2WP session engine.
//!
//! One task owns the transport, the server-role [`rclweb::Session`] state
//! machine, the per-channel sequence domains, and the sample queue. The core
//! crate does all wire parsing; this module wires parsed messages to the ROS
//! backend and builds the responses. Every outbound control frame is
//! re-parsed with the core parser and recorded through the session state
//! machine before it is sent, so a message builder that drifts from the
//! contract fails at the source instead of on the peer.

use crate::backend::{
  ActionInbound, BackendError, ChannelSpec, EntityId, GraphEndpointInfo, RosBackend,
  ServiceRequest, SubscriptionContinuity, SubscriptionSample,
};
use crate::budgets::SampleWriteQueue;
use crate::config::{ActiveTransport, GatewayConfig, new_session_id};
use crate::control;
use crate::qos::{RequestedQos, resolve_effective};
use crate::resume::{self, ResumeRegistry};
use bytes::Bytes;
use futures_util::{StreamExt, stream::FuturesUnordered};
use rclweb::protocol::bootstrap::CAP_DYNAMIC_JAZZY_TOPIC;
use rclweb::protocol::control::{
  CONTROL_KIND_AUTHENTICATE, CONTROL_KIND_CLOSE_CHANNEL, CONTROL_KIND_ERROR,
  CONTROL_KIND_HEARTBEAT, CONTROL_KIND_OPEN_CHANNEL, CONTROL_KIND_SCHEMA_REQUEST,
  CONTROL_KIND_SESSION_RESUME,
};
use rclweb::protocol::extension::{OPERATION_ID_EXTENSION_TYPE, R2wpExtension};
use rclweb::protocol::frame::{FLAG_RETAINED, FLAG_ROS_RELIABLE};
use rclweb::session::{OperationKind, ReplayHistory};
use rclweb::{
  BootstrapErrorRecord, BootstrapRecord, CborValue, ControlMessage, FrameHeader, FrameOptions,
  FramePayload, OPCODE_ACTION_CANCEL, OPCODE_ACTION_FEEDBACK, OPCODE_ACTION_GOAL,
  OPCODE_ACTION_RESULT, OPCODE_ACTION_STATUS, OPCODE_CONTROL_CBOR, OPCODE_ROS_SAMPLE,
  OPCODE_SERVICE_REQUEST, OPCODE_SERVICE_RESPONSE, ProtocolError, Role, ServerHello, Session,
  encode_bootstrap_error, encode_control_frame, encode_extension_area, encode_frame,
  encode_server_hello, parse_bootstrap, parse_frame, write_frame_header,
};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const DYNAMIC_GRAPH_REFRESH: Duration = Duration::from_secs(3);
const DYNAMIC_LOOKUP_TIMEOUT: Duration = Duration::from_millis(250);
const DYNAMIC_REQUEST_SPACING: Duration = Duration::from_millis(50);
use tokio::sync::mpsc;

/// Transport failure (connection-fatal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
  pub reason: String,
}

impl std::fmt::Display for TransportError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "transport error: {}", self.reason)
  }
}

impl std::error::Error for TransportError {}

/// Binary message transport (one complete bootstrap record or frame per
/// message, per the R2WP WebSocket profile).
pub trait Transport: Send {
  /// Next complete binary message; `None` when the peer closed.
  fn recv(&mut self) -> impl Future<Output = Option<Result<Bytes, TransportError>>> + Send;
  /// Send one complete binary message.
  fn send(&mut self, bytes: Bytes) -> impl Future<Output = Result<(), TransportError>> + Send;
  /// Initiate an orderly transport close (best effort).
  fn close(&mut self) -> impl Future<Output = ()> + Send;
}

pub(crate) struct ChannelRuntime {
  resume: Option<RetainedChannel>,
  kind: OperationKind,
  entity: EntityId,
  reliable: bool,
  transient_local: bool,
  priority: u8,
  seq_out: u64,
  seq_in: u64,
  /// Per-(operation_id) outbound sequences for service/action responses.
  op_seq_out: HashMap<[u8; 16], u64>,
  /// Per-(operation_id) inbound sequences for service/action requests.
  op_seq_in: HashMap<[u8; 16], u64>,
}

struct RetainedChannel {
  history: ReplayHistory<Bytes>,
  continuity: SubscriptionContinuity,
}

struct ConnState<'a> {
  config: &'a GatewayConfig,
  active: ActiveTransport,
  session: Session,
  frame_options: FrameOptions,
  server_hello: Option<ServerHello>,
  control_seq_out: u64,
  control_seq_in: u64,
  heartbeat_counter: u64,
  channels: HashMap<u32, ChannelRuntime>,
  graph_generation: Option<u64>,
  dynamic_claims: Vec<(String, String, String)>,
  last_dynamic_graph: Option<Instant>,
  last_schema_request: Option<Instant>,
  /// Effective identity from Authenticate (SessionReady field 21); ACL input.
  subject: String,
  resume_id: Option<resume::ResumeId>,
  pending_action_goals: HashSet<(u32, [u8; 16])>,
  pending_action_cancels: HashSet<(u32, [u8; 16])>,
}

#[derive(Default)]
struct Outcome {
  outbound: Vec<Bytes>,
  close: bool,
  action_work: Option<DeferredActionWork>,
}

const MAX_PENDING_GOALS: usize = 64;

struct DeferredActionWork {
  cancel: bool,
  channel_id: u32,
  entity: EntityId,
  operation_id: [u8; 16],
  payload: Bytes,
}

const BOOTSTRAP_ERROR_CODES: [u8; 6] = [1, 2, 4, 16, 24, 25];

fn bootstrap_error_code(err: &ProtocolError) -> u8 {
  let code = err.code as u8;
  if BOOTSTRAP_ERROR_CODES.contains(&code) { code } else { 1 }
}

/// Wire error codes are 1..=28 excluding 20; anything else degrades to
/// protocol_violation.
fn wire_error_code(err: &ProtocolError) -> u8 {
  let code = err.code as u8;
  if (1..=28).contains(&code) && code != 20 { code } else { 25 }
}

fn frame_operation_id(frame: &rclweb::DecodedFrame<'_>) -> Option<[u8; 16]> {
  for ext in &frame.extensions {
    if ext.type_id == OPERATION_ID_EXTENSION_TYPE && ext.value.len() == 16 {
      let mut id = [0u8; 16];
      id.copy_from_slice(ext.value);
      return Some(id);
    }
  }
  None
}

impl<'a> ConnState<'a> {
  fn new(config: &'a GatewayConfig, active: ActiveTransport) -> Self {
    Self {
      config,
      active,
      session: Session::new(Role::Server),
      frame_options: FrameOptions::default(),
      server_hello: None,
      control_seq_out: 0,
      control_seq_in: 0,
      heartbeat_counter: 0,
      channels: HashMap::new(),
      graph_generation: None,
      dynamic_claims: Vec::new(),
      last_dynamic_graph: None,
      last_schema_request: None,
      subject: crate::auth::ANONYMOUS_SUBJECT.to_owned(),
      resume_id: None,
      pending_action_goals: HashSet::new(),
      pending_action_cancels: HashSet::new(),
    }
  }

  /// Encode, self-parse, record, and queue one outbound control message.
  /// A failure here is a builder bug; the connection closes.
  fn push_control(&mut self, outcome: &mut Outcome, message: &CborValue<'_>) -> bool {
    let Ok(bytes) = encode_control_frame(0, self.control_seq_out, message) else {
      outcome.close = true;
      return false;
    };
    let recorded = match parse_frame(&bytes, Some(&self.frame_options)) {
      Ok(frame) => self.session.record_send_frame(&frame).is_ok(),
      Err(_) => false,
    };
    debug_assert!(recorded, "outbound control message failed self-parse");
    if !recorded {
      outcome.close = true;
      return false;
    }
    self.control_seq_out += 1;
    outcome.outbound.push(Bytes::from(bytes));
    true
  }

  /// Encode, self-parse, record, and queue one outbound application frame
  /// (service/action) with an optional `OPERATION_ID` extension.
  fn push_app_frame(
    &mut self,
    outcome: &mut Outcome,
    header: &FrameHeader,
    operation_id: Option<[u8; 16]>,
    payload: &[u8],
  ) -> bool {
    let extension_area = if let Some(opid) = operation_id {
      let ext =
        R2wpExtension { type_id: OPERATION_ID_EXTENSION_TYPE, critical: true, value: &opid };
      match encode_extension_area(&[ext]) {
        Ok(area) => area,
        Err(_) => {
          outcome.close = true;
          return false;
        }
      }
    } else {
      Vec::new()
    };
    let Ok(bytes) = encode_frame(header, &extension_area, payload) else {
      outcome.close = true;
      return false;
    };
    let recorded = match parse_frame(&bytes, Some(&self.frame_options)) {
      Ok(frame) => self.session.record_send_frame(&frame).is_ok(),
      Err(_) => false,
    };
    debug_assert!(recorded, "outbound app frame failed self-parse");
    if !recorded {
      outcome.close = true;
      return false;
    }
    outcome.outbound.push(Bytes::from(bytes));
    true
  }

  fn push_bootstrap_error(&mut self, outcome: &mut Outcome, code: u8, message: &str) {
    let record = BootstrapErrorRecord { code, message: Some(message.to_owned()), detail: None };
    if let Ok(bytes) = encode_bootstrap_error(&record) {
      outcome.outbound.push(Bytes::from(bytes));
    }
    outcome.close = true;
  }

  fn fail_session(&mut self, outcome: &mut Outcome, err: &ProtocolError) {
    if self.session.phase().in_selected_plane() {
      let message = control::session_error(wire_error_code(err), err.reason);
      self.push_control(outcome, &message);
    } else {
      self.push_bootstrap_error(outcome, bootstrap_error_code(err), err.reason);
    }
    outcome.close = true;
  }

  async fn handle_inbound<B: RosBackend>(
    &mut self,
    bytes: &Bytes,
    backend: &B,
    sample_tx: &mpsc::Sender<SubscriptionSample>,
    service_tx: &mpsc::Sender<ServiceRequest>,
    action_tx: &mpsc::Sender<ActionInbound>,
    offer_resume: bool,
  ) -> Outcome {
    let mut outcome = Outcome::default();
    if self.session.phase().is_terminal() {
      outcome.close = true;
      return outcome;
    }
    if !self.session.phase().in_selected_plane() {
      self.handle_bootstrap(bytes.as_ref(), &mut outcome, offer_resume);
      return outcome;
    }
    self.handle_frame(bytes, backend, sample_tx, service_tx, action_tx, &mut outcome).await;
    outcome
  }

  fn handle_bootstrap(&mut self, bytes: &[u8], outcome: &mut Outcome, offer_resume: bool) {
    let record = match parse_bootstrap(bytes) {
      Ok(record) => record,
      Err(err) => {
        self.push_bootstrap_error(outcome, bootstrap_error_code(&err), err.reason);
        return;
      }
    };
    if let Err(err) = self.session.ingest_bootstrap(&record) {
      self.push_bootstrap_error(outcome, bootstrap_error_code(&err), err.reason);
      return;
    }
    let BootstrapRecord::ClientHello(hello) = &record else {
      // ingest_bootstrap rejects server-originated records from the peer.
      outcome.close = true;
      return;
    };
    match control::negotiate_server_hello(hello, self.config, self.active) {
      Ok(mut server_hello) => {
        if offer_resume && hello.extension_capabilities.contains(&resume::CAPABILITY) {
          server_hello.extension_capabilities.insert(0, resume::CAPABILITY);
        }
        match encode_server_hello(&server_hello) {
          Ok(response) => {
            let recorded = self
              .session
              .record_send_bootstrap(&BootstrapRecord::ServerHello(server_hello.clone()))
              .is_ok();
            debug_assert!(recorded, "server hello failed to record");
            if !recorded {
              outcome.close = true;
              return;
            }
            self.server_hello = Some(server_hello);
            outcome.outbound.push(Bytes::from(response));
          }
          Err(_) => outcome.close = true,
        }
      }
      Err(code) => {
        self.push_bootstrap_error(outcome, code, "hello_negotiation_failed");
      }
    }
  }

  async fn handle_frame<B: RosBackend>(
    &mut self,
    bytes: &Bytes,
    backend: &B,
    sample_tx: &mpsc::Sender<SubscriptionSample>,
    service_tx: &mpsc::Sender<ServiceRequest>,
    action_tx: &mpsc::Sender<ActionInbound>,
    outcome: &mut Outcome,
  ) {
    let frame = match parse_frame(bytes.as_ref(), Some(&self.frame_options)) {
      Ok(frame) => frame,
      Err(err) => {
        self.fail_session(outcome, &err);
        return;
      }
    };
    let effects = match self.session.ingest_frame(&frame) {
      Ok(effects) => effects,
      Err(err) => {
        self.fail_session(outcome, &err);
        return;
      }
    };

    match frame.opcode {
      OPCODE_CONTROL_CBOR => {
        // Reliable control stream: exact-next sequence (step 25).
        if frame.sequence != self.control_seq_in {
          let err = ProtocolError::protocol_violation("control_sequence_mismatch", 8, 25);
          self.fail_session(outcome, &err);
          return;
        }
        self.control_seq_in += 1;
        let FramePayload::Control(msg) = &frame.payload else {
          // parse_frame guarantees a control payload for this opcode.
          outcome.close = true;
          return;
        };
        self
          .handle_control(msg, &effects, backend, sample_tx, service_tx, action_tx, outcome)
          .await;
      }
      OPCODE_ROS_SAMPLE => {
        self.handle_publish_sample(&frame, bytes, backend, outcome).await;
      }
      OPCODE_SERVICE_REQUEST | OPCODE_SERVICE_RESPONSE => {
        self.handle_service_frame(&frame, bytes, backend, outcome).await;
      }
      OPCODE_ACTION_GOAL
      | OPCODE_ACTION_CANCEL
      | OPCODE_ACTION_FEEDBACK
      | OPCODE_ACTION_RESULT
      | OPCODE_ACTION_STATUS => {
        self.handle_action_frame(&frame, bytes, backend, outcome).await;
      }
      _ => {
        // The session state machine rejects other opcodes in v0.1.
      }
    }
  }

  async fn push_graph_snapshot<B: RosBackend>(
    &mut self,
    backend: &B,
    outcome: &mut Outcome,
    generation: u64,
  ) {
    let view = match backend.graph_view().await {
      Ok(view) => view,
      Err(err) => {
        let message = control::session_error(err.code, &err.message);
        self.push_control(outcome, &message);
        outcome.close = true;
        return;
      }
    };
    let snap = if let Some(topics) = self.dynamic_topics() {
      let claims = tokio::time::timeout(DYNAMIC_LOOKUP_TIMEOUT, async {
        let mut claims = Vec::new();
        let max = self.dynamic_description_limit();
        for topic in topics {
          let mut endpoints =
            view.endpoints.iter().filter(|e| e.name == topic && self.dynamic_visible(e));
          let Some(e) = endpoints.next() else { continue };
          if endpoints.any(|other| other.type_name != e.type_name) {
            continue;
          }
          let Ok((hash, description)) = backend.describe_topic_rihs(&e.type_name).await else {
            continue;
          };
          if valid_dynamic_hash(&hash) && !description.is_empty() && description.len() <= max {
            claims.push((topic, e.type_name.clone(), hash));
          }
        }
        claims
      })
      .await
      .unwrap_or_default();
      self.dynamic_claims = claims;
      self.last_dynamic_graph = Some(Instant::now());
      control::graph_snapshot_with_rihs(
        self.config,
        &control::ZERO_CORRELATION,
        generation,
        &view,
        &self.dynamic_claims,
      )
    } else {
      control::graph_snapshot(self.config, &control::ZERO_CORRELATION, generation, &view)
    };
    if self.push_control(outcome, &snap) {
      self.graph_generation = Some(generation);
    }
  }

  fn dynamic_topics(&self) -> Option<Vec<String>> {
    self
      .server_hello
      .as_ref()?
      .extension_capabilities
      .contains(&CAP_DYNAMIC_JAZZY_TOPIC)
      .then(control::dynamic_topic_allowlist)
      .flatten()
  }

  fn dynamic_description_limit(&self) -> usize {
    self.server_hello.as_ref().map_or(0, |hello| {
      (hello
        .effective_limits
        .max_control_payload_bytes
        .min(hello.effective_limits.max_message_bytes) as usize)
        .saturating_sub(768)
        .min(control::MAX_DYNAMIC_DESCRIPTION_BYTES)
    })
  }

  fn dynamic_visible(&self, e: &GraphEndpointInfo) -> bool {
    e.kind == 0
      && e.domain_id == self.config.domain_id
      && e.type_name.len() <= 256
      && e.type_name.contains("/msg/")
      && (!matches!(self.config.acl_mode, crate::acl::AclMode::Enforce)
        || self.config.acl.as_ref().is_some_and(|policy| {
          policy.allow(&self.subject, crate::acl::AclOperation::Subscribe, &e.name)
        }))
  }

  async fn handle_dynamic_schema<B: RosBackend>(
    &mut self,
    msg: &ControlMessage<'_>,
    backend: &B,
    outcome: &mut Outcome,
  ) {
    let Some(allowed) = self.dynamic_topics() else { return };
    let Some(correlation) = field_bytes(msg, 2) else { return };
    let Some(type_name) = field_text(msg, 4) else { return };
    let Some(identity) = msg.fields.get(&3) else { return };
    let expected = match identity {
      CborValue::Map(fields) => {
        let get = |key| {
          fields.iter().find_map(|(k, v)| match v {
            CborValue::Text(text) if *k == key => Some(text.as_ref()),
            _ => None,
          })
        };
        get(2)
          .filter(|hash| get(1) == Some(rclweb::SCHEME_REP2011_RIHS) && valid_dynamic_hash(hash))
      }
      _ => None,
    };
    let now = Instant::now();
    let spaced = self
      .last_schema_request
      .is_none_or(|last| now.duration_since(last) >= DYNAMIC_REQUEST_SPACING);
    if spaced {
      self.last_schema_request = Some(now);
    }
    let description = if let Some(hash) = expected.filter(|_| spaced) {
      let max = self.dynamic_description_limit();
      tokio::time::timeout(DYNAMIC_LOOKUP_TIMEOUT, async {
        // Only an identity already advertised to this authenticated session
        // can be fetched, and the authorized topic must still exist.
        let view = backend.graph_view().await.ok()?;
        let visible = view.endpoints.iter().any(|e| {
          e.type_name == type_name
            && self.dynamic_visible(e)
            && allowed.contains(&e.name)
            && self
              .dynamic_claims
              .iter()
              .any(|(topic, typ, prior)| topic == &e.name && typ == type_name && prior == hash)
            && !view.endpoints.iter().any(|candidate| {
              candidate.name == e.name
                && self.dynamic_visible(candidate)
                && candidate.type_name != type_name
            })
        });
        if !visible {
          return None;
        }
        let (actual, description) = backend.describe_topic_rihs(type_name).await.ok()?;
        (actual == hash && !description.is_empty() && description.len() <= max)
          .then_some(description)
      })
      .await
      .ok()
      .flatten()
    } else {
      None
    };
    let response = control::dynamic_schema_response(
      self.config.support_row,
      correlation,
      type_name,
      identity,
      description.as_deref(),
    );
    self.push_control(outcome, &response);
  }

  async fn push_graph_delta_for_endpoint(
    &mut self,
    outcome: &mut Outcome,
    endpoint: &GraphEndpointInfo,
  ) {
    let Some(base) = self.graph_generation else {
      return;
    };
    let generation = base.saturating_add(1);
    let ops = vec![control::graph_delta_add_endpoint(endpoint, self.config.support_row)];
    let delta =
      control::graph_delta(self.config, &control::ZERO_CORRELATION, base, generation, ops);
    if self.push_control(outcome, &delta) {
      self.graph_generation = Some(generation);
    }
  }

  #[allow(clippy::too_many_arguments)]
  async fn handle_control<B: RosBackend>(
    &mut self,
    msg: &ControlMessage<'_>,
    effects: &rclweb::SessionEffects,
    backend: &B,
    sample_tx: &mpsc::Sender<SubscriptionSample>,
    service_tx: &mpsc::Sender<ServiceRequest>,
    action_tx: &mpsc::Sender<ActionInbound>,
    outcome: &mut Outcome,
  ) {
    match msg.kind {
      CONTROL_KIND_AUTHENTICATE => {
        let correlation = field_bytes(msg, 2).unwrap_or(&control::ZERO_CORRELATION);
        let scheme = field_text(msg, 16).unwrap_or("");
        let token = field_bytes(msg, 17).unwrap_or(&[]);
        let decision = crate::auth::authenticate(self.config, scheme, token);
        if !decision.allow
          || (self
            .server_hello
            .as_ref()
            .is_some_and(|hello| hello.extension_capabilities.contains(&resume::CAPABILITY))
            && (scheme != "token" || decision.subject.is_empty()))
        {
          let err = control::session_error_with_correlation(
            correlation,
            crate::auth::AUTHENTICATION_FAILED,
            &decision.reason,
          );
          let _ = self.push_control(outcome, &err);
          outcome.close = true;
          return;
        }
        let Some(server_hello) = self.server_hello.clone() else {
          outcome.close = true;
          return;
        };
        self.subject = decision.subject.clone();
        let session_id = new_session_id();
        if server_hello.extension_capabilities.contains(&resume::CAPABILITY) {
          self.resume_id = Some(session_id);
        }
        let ready = control::session_ready(
          self.config,
          &server_hello,
          correlation,
          &session_id,
          &decision.subject,
        );
        if !self.push_control(outcome, &ready) {
          return;
        }
        self.push_graph_snapshot(backend, outcome, 1).await;
      }
      CONTROL_KIND_SCHEMA_REQUEST => self.handle_dynamic_schema(msg, backend, outcome).await,
      CONTROL_KIND_OPEN_CHANNEL => {
        if let Some(channel_id) = effects.channel_opened {
          self
            .open_channel(channel_id, msg, backend, sample_tx, service_tx, action_tx, outcome)
            .await;
        }
      }
      CONTROL_KIND_CLOSE_CHANNEL => {
        if let Some(channel_id) = effects.channel_closed
          && let Some(runtime) = self.channels.remove(&channel_id)
        {
          backend.destroy(runtime.entity).await;
        }
      }
      CONTROL_KIND_HEARTBEAT => {
        self.heartbeat_counter += 1;
        let reply = control::heartbeat(self.heartbeat_counter);
        self.push_control(outcome, &reply);
        if self.dynamic_topics().is_some()
          && self.last_dynamic_graph.is_none_or(|last| last.elapsed() >= DYNAMIC_GRAPH_REFRESH)
        {
          let generation = self.graph_generation.unwrap_or(0).saturating_add(1);
          self.push_graph_snapshot(backend, outcome, generation).await;
        }
      }
      CONTROL_KIND_ERROR if effects.session_error => {
        outcome.close = true;
      }
      _ => {}
    }
  }

  #[allow(clippy::too_many_arguments)]
  async fn open_channel<B: RosBackend>(
    &mut self,
    channel_id: u32,
    msg: &ControlMessage<'_>,
    backend: &B,
    sample_tx: &mpsc::Sender<SubscriptionSample>,
    service_tx: &mpsc::Sender<ServiceRequest>,
    action_tx: &mpsc::Sender<ActionInbound>,
    outcome: &mut Outcome,
  ) {
    let correlation = field_bytes(msg, 2).unwrap_or(&control::ZERO_CORRELATION);
    let correlation = correlation.to_vec();
    let kind = match field_uint(msg, 30) {
      Some(0) => OperationKind::TopicSubscribe,
      Some(1) => OperationKind::TopicPublish,
      Some(2) => OperationKind::ServiceClient,
      Some(3) => OperationKind::ServiceServer,
      Some(4) => OperationKind::ActionClient,
      Some(5) => OperationKind::ActionServer,
      _ => {
        // The session state machine already rejected other kinds.
        outcome.close = true;
        return;
      }
    };
    let topic = field_text(msg, 31).unwrap_or_default().to_owned();
    let type_name = field_text(msg, 4).unwrap_or_default().to_owned();
    let priority = field_uint(msg, 32).unwrap_or(2) as u8;

    let failure: Option<(u8, &str)> = if field_text(msg, 8) != Some(self.config.support_row.id) {
      Some((25, "support_row_mismatch"))
    } else if field_uint(msg, 9) != Some(u64::from(self.config.domain_id)) {
      Some((12, "domain_not_served"))
    } else if field_uint(msg, 5) != Some(1) {
      // v0.1 serves CDR1 sample payloads only.
      Some((8, "unsupported_payload_encoding"))
    } else {
      None
    };
    if self.resume_id.is_some() && self.session.consumed_channel_count() > 64 {
      self.push_control(outcome, &control::session_error(13, "resume_channel_id_budget_exhausted"));
      outcome.close = true;
      return;
    }
    if let Some((code, reason)) = failure {
      let reply = control::channel_ready_error(&correlation, channel_id, code, reason);
      self.push_control(outcome, &reply);
      return;
    }

    // R4-01 channel ACL: default-deny in enforce mode, wire code 12 on deny.
    if let crate::acl::AclMode::Enforce = self.config.acl_mode {
      let operation = crate::acl::AclOperation::from_kind(kind);
      let allow = self
        .config
        .acl
        .as_ref()
        .is_some_and(|policy| policy.allow(&self.subject, operation, &topic));
      crate::acl::emit_channel_audit(
        self.config,
        &self.subject,
        operation,
        &topic,
        &type_name,
        allow,
      );
      if !allow {
        let reply = control::channel_ready_error(
          &correlation,
          channel_id,
          crate::acl::PERMISSION_DENIED,
          "permission_denied",
        );
        self.push_control(outcome, &reply);
        return;
      }
    }

    // Explicit checked identities are verified before creating a ROS entity.
    // Legacy placeholders and the frozen Phase 1 entries keep their path.
    if matches!(kind, OperationKind::TopicSubscribe | OperationKind::TopicPublish)
      && (self.config.support_row.ros_distro == "jazzy" || self.config.support_row.id == "H-FT")
    {
      let row = self.config.support_row;
      let humble = row.id == "H-FT";
      let demo = if humble { control::BUNDLE_DEMO } else { control::RIHS_DEMO };
      let checked = match topic_identity_to_verify(msg, &type_name, row.schema_scheme(), demo) {
        Ok(Some(expected)) if humble => backend.verify_topic_bundle(&type_name, expected).await,
        Ok(Some(expected)) => backend.verify_topic_rihs(&type_name, expected).await,
        Ok(None) => Ok(()),
        Err(err) => Err(err),
      };
      if let Err(err) = checked {
        let reply = control::channel_ready_error(&correlation, channel_id, err.code, &err.message);
        self.push_control(outcome, &reply);
        return;
      }
    }

    let requested = msg.fields.get(&11).map(RequestedQos::from_wire).unwrap_or_default();
    let effective = resolve_effective(&requested);
    let spec = ChannelSpec {
      channel_id,
      topic: topic.clone(),
      type_name: type_name.clone(),
      qos: effective,
    };
    let retained = if self.resume_id.is_some() {
      if kind != OperationKind::TopicSubscribe
        || !effective.reliable
        || !effective.transient_local
        || effective.keep_all
        || effective.depth > resume::RETAINED_FRAMES as u32
        || !self.channels.is_empty()
      {
        let reply = control::channel_ready_error(
          &correlation,
          channel_id,
          12,
          "resume_profile_requires_one_reliable_transient_subscription",
        );
        self.push_control(outcome, &reply);
        return;
      }
      Some(RetainedChannel {
        history: ReplayHistory::new(resume::RETAINED_FRAMES, resume::RETAINED_BYTES),
        continuity: SubscriptionContinuity::default(),
      })
    } else {
      None
    };
    let created = match kind {
      OperationKind::TopicSubscribe if retained.is_some() => {
        backend
          .create_tracked_subscription(
            &spec,
            sample_tx.clone(),
            retained.as_ref().expect("retained").continuity.clone(),
          )
          .await
      }
      OperationKind::TopicSubscribe => backend.create_subscription(&spec, sample_tx.clone()).await,
      OperationKind::TopicPublish => backend.create_publisher(&spec).await,
      OperationKind::ServiceClient => backend.create_client(&spec).await,
      OperationKind::ServiceServer => backend.create_service(&spec, service_tx.clone()).await,
      OperationKind::ActionClient => {
        backend.create_action_client_with_events(&spec, action_tx.clone()).await
      }
      OperationKind::ActionServer => backend.create_action_server(&spec, action_tx.clone()).await,
    };
    match created {
      Ok(entity) => {
        let reliable = match kind {
          OperationKind::ServiceClient
          | OperationKind::ServiceServer
          | OperationKind::ActionClient
          | OperationKind::ActionServer => true,
          _ => effective.reliable,
        };
        self.channels.insert(
          channel_id,
          ChannelRuntime {
            resume: retained,
            kind,
            entity,
            reliable,
            transient_local: effective.transient_local,
            priority,
            seq_out: 0,
            seq_in: 0,
            op_seq_out: HashMap::new(),
            op_seq_in: HashMap::new(),
          },
        );
        let reply = match kind {
          OperationKind::ServiceClient | OperationKind::ServiceServer => {
            control::channel_ready_service_allow(self.config, &correlation, channel_id, priority)
          }
          OperationKind::ActionClient | OperationKind::ActionServer => {
            control::channel_ready_action_allow(self.config, &correlation, channel_id, priority)
          }
          _ => control::channel_ready_allow(
            self.config,
            &correlation,
            channel_id,
            priority,
            &effective,
          ),
        };
        if !self.push_control(outcome, &reply) {
          if let Some(runtime) = self.channels.remove(&channel_id) {
            backend.destroy(runtime.entity).await;
          }
          return;
        }
        // Prefer emitting a GraphDelta when the mock graph gains an endpoint.
        if self.dynamic_topics().is_none()
          && let Ok(view) = backend.graph_view().await
          && let Some(endpoint) =
            view.endpoints.iter().find(|ep| ep.name == topic && ep.type_name == type_name)
        {
          self.push_graph_delta_for_endpoint(outcome, endpoint).await;
        }
      }
      Err(err) => {
        let reply = control::channel_ready_error(&correlation, channel_id, err.code, &err.message);
        self.push_control(outcome, &reply);
      }
    }
  }

  async fn handle_publish_sample<B: RosBackend>(
    &mut self,
    frame: &rclweb::DecodedFrame<'_>,
    inbound: &Bytes,
    backend: &B,
    outcome: &mut Outcome,
  ) {
    // Session state machine validated readiness, channel state, and
    // direction; steps 23–25 (flags vs effective QoS, sequence) live here.
    let Some(runtime) = self.channels.get_mut(&frame.channel_id) else {
      outcome.close = true;
      return;
    };
    debug_assert_eq!(runtime.kind, OperationKind::TopicPublish);
    let reliable_flag = frame.flags & FLAG_ROS_RELIABLE != 0;
    if reliable_flag != runtime.reliable {
      let err = ProtocolError::unsupported_flags("ros_reliable_iff_effective", 2, 23);
      self.fail_session(outcome, &err);
      return;
    }
    if frame.flags & FLAG_RETAINED != 0 && !runtime.transient_local {
      let err = ProtocolError::unsupported_flags("retained_requires_transient_local", 2, 24);
      self.fail_session(outcome, &err);
      return;
    }
    if runtime.reliable {
      if frame.sequence != runtime.seq_in {
        let err = ProtocolError::protocol_violation("reliable_sequence_mismatch", 8, 25);
        self.fail_session(outcome, &err);
        return;
      }
      runtime.seq_in += 1;
    } else if frame.sequence >= runtime.seq_in {
      // Best-effort: gaps admit (sequence_gap disposition).
      if frame.sequence > runtime.seq_in {
        crate::telemetry::PROCESS_TELEMETRY.add_sequence_gap(1);
      }
      runtime.seq_in = frame.sequence + 1;
    } else {
      // Stale sequence disposition: drop without error.
      crate::telemetry::PROCESS_TELEMETRY.add_stale_sequence(1);
      return;
    }
    let FramePayload::Application(_) = &frame.payload else {
      outcome.close = true;
      return;
    };
    let entity = runtime.entity;
    let channel_id = frame.channel_id;
    if let Err(err) = backend.publish(entity, frame_payload_bytes(inbound, frame)).await {
      let reply = control::channel_error(channel_id, err.code, &err.message);
      self.push_control(outcome, &reply);
    }
  }

  fn next_op_seq_out(runtime: &mut ChannelRuntime, opid: [u8; 16]) -> u64 {
    let entry = runtime.op_seq_out.entry(opid).or_insert(0);
    let seq = *entry;
    *entry = seq.saturating_add(1);
    seq
  }

  fn admit_op_seq_in(
    runtime: &mut ChannelRuntime,
    opid: [u8; 16],
    sequence: u64,
  ) -> Result<(), ()> {
    let entry = runtime.op_seq_in.entry(opid).or_insert(0);
    if sequence != *entry {
      return Err(());
    }
    *entry = sequence.saturating_add(1);
    Ok(())
  }

  async fn handle_service_frame<B: RosBackend>(
    &mut self,
    frame: &rclweb::DecodedFrame<'_>,
    inbound: &Bytes,
    backend: &B,
    outcome: &mut Outcome,
  ) {
    let Some(runtime) = self.channels.get_mut(&frame.channel_id) else {
      outcome.close = true;
      return;
    };
    let Some(opid) = frame_operation_id(frame) else {
      let err = ProtocolError::protocol_violation("missing_operation_id", 0, 25);
      self.fail_session(outcome, &err);
      return;
    };
    if Self::admit_op_seq_in(runtime, opid, frame.sequence).is_err() {
      let err = ProtocolError::protocol_violation("reliable_sequence_mismatch", 8, 25);
      self.fail_session(outcome, &err);
      return;
    }
    let FramePayload::Application(_) = &frame.payload else {
      outcome.close = true;
      return;
    };
    let entity = runtime.entity;
    let channel_id = frame.channel_id;
    let kind = runtime.kind;
    let priority = runtime.priority;
    let payload = frame_payload_bytes(inbound, frame);

    match (kind, frame.opcode) {
      (OperationKind::ServiceClient, OPCODE_SERVICE_REQUEST) => {
        match backend.call(entity, opid, payload).await {
          Ok(response) => {
            let Some(runtime) = self.channels.get_mut(&channel_id) else {
              return;
            };
            let seq = Self::next_op_seq_out(runtime, opid);
            let header = FrameHeader {
              version: 0,
              opcode: OPCODE_SERVICE_RESPONSE,
              flags: FLAG_ROS_RELIABLE,
              channel_id,
              sequence: seq,
              source_time_ns: 0,
              priority,
              clock_id: 0,
            };
            self.push_app_frame(outcome, &header, Some(opid), &response);
          }
          Err(err) => {
            let reply = control::channel_error(channel_id, err.code, &err.message);
            self.push_control(outcome, &reply);
          }
        }
      }
      (OperationKind::ServiceServer, OPCODE_SERVICE_RESPONSE) => {
        if let Err(err) = backend.send_service_response(entity, opid, payload).await {
          let reply = control::channel_error(channel_id, err.code, &err.message);
          self.push_control(outcome, &reply);
        }
      }
      _ => {
        // Direction mismatches are rejected by the session SM first.
      }
    }
  }

  async fn handle_action_frame<B: RosBackend>(
    &mut self,
    frame: &rclweb::DecodedFrame<'_>,
    inbound: &Bytes,
    backend: &B,
    outcome: &mut Outcome,
  ) {
    let Some(runtime) = self.channels.get_mut(&frame.channel_id) else {
      outcome.close = true;
      return;
    };
    let Some(opid) = frame_operation_id(frame) else {
      let err = ProtocolError::protocol_violation("missing_operation_id", 0, 25);
      self.fail_session(outcome, &err);
      return;
    };
    // ACTION_STATUS may use the all-zero stream id; still track sequences.
    if Self::admit_op_seq_in(runtime, opid, frame.sequence).is_err() {
      let err = ProtocolError::protocol_violation("reliable_sequence_mismatch", 8, 25);
      self.fail_session(outcome, &err);
      return;
    }
    let FramePayload::Application(_) = &frame.payload else {
      outcome.close = true;
      return;
    };
    let entity = runtime.entity;
    let channel_id = frame.channel_id;
    let kind = runtime.kind;
    let payload = frame_payload_bytes(inbound, frame);

    match (kind, frame.opcode) {
      (OperationKind::ActionClient, OPCODE_ACTION_GOAL) => {
        if self.pending_action_goals.len() + self.pending_action_cancels.len() >= MAX_PENDING_GOALS
          || !self.pending_action_goals.insert((channel_id, opid))
        {
          let reply = control::channel_error(channel_id, 13, "action_goal_pending_limit");
          self.push_control(outcome, &reply);
          return;
        }
        outcome.action_work = Some(DeferredActionWork {
          cancel: false,
          channel_id,
          entity,
          operation_id: opid,
          payload,
        });
      }
      (OperationKind::ActionClient, OPCODE_ACTION_CANCEL) => {
        // Ignore a cancel that races a terminal result or is already pending.
        // A cancellation attempt must never fail another operation's promise.
        let key = (channel_id, opid);
        if self.pending_action_goals.contains(&key)
          && self.pending_action_cancels.len() < MAX_PENDING_GOALS
          && self.pending_action_cancels.insert(key)
        {
          outcome.action_work = Some(DeferredActionWork {
            cancel: true,
            channel_id,
            entity,
            operation_id: opid,
            payload,
          });
        }
      }
      (OperationKind::ActionServer, OPCODE_ACTION_FEEDBACK) => {
        if let Err(err) = backend.send_action_feedback(entity, opid, payload).await {
          let reply = control::channel_error(channel_id, err.code, &err.message);
          self.push_control(outcome, &reply);
        }
      }
      (OperationKind::ActionServer, OPCODE_ACTION_RESULT) => {
        if let Err(err) = backend.send_action_result(entity, opid, payload).await {
          let reply = control::channel_error(channel_id, err.code, &err.message);
          self.push_control(outcome, &reply);
        }
      }
      (OperationKind::ActionServer, OPCODE_ACTION_STATUS) => {
        if let Err(err) = backend.send_action_status(entity, opid, payload).await {
          let reply = control::channel_error(channel_id, err.code, &err.message);
          self.push_control(outcome, &reply);
        }
      }
      _ => {}
    }
  }

  /// Fill the reserved header prefix of a subscription sample in place.
  fn frame_sample(&mut self, sample: SubscriptionSample) -> Option<Bytes> {
    let runtime = self.channels.get_mut(&sample.channel_id)?;
    if runtime.kind != OperationKind::TopicSubscribe {
      return None;
    }
    let payload_len = sample.frame_buf.len() - crate::backend::SAMPLE_HEADER_PREFIX;
    let header = FrameHeader {
      version: 0,
      opcode: OPCODE_ROS_SAMPLE,
      flags: if runtime.reliable { FLAG_ROS_RELIABLE } else { 0 },
      channel_id: sample.channel_id,
      sequence: runtime.seq_out,
      source_time_ns: 0,
      priority: runtime.priority,
      clock_id: 0,
    };
    let mut frame_buf = sample.frame_buf;
    write_frame_header(&header, payload_len as u32, 0, &mut frame_buf).ok()?;
    runtime.seq_out += 1;
    crate::telemetry::PROCESS_TELEMETRY.record_sample_framed();
    Some(Bytes::from(frame_buf))
  }

  /// Record the newest sample before the physical send, so a send failure
  /// cannot lose an accepted gateway sequence across detach.
  fn retain_live_sample(&mut self, sample: SubscriptionSample) -> Option<Bytes> {
    let channel_id = sample.channel_id;
    let frame_cost = sample.frame_buf.capacity();
    let retained = self.channels.get(&channel_id)?.resume.as_ref()?;
    let runtime = self.channels.get(&channel_id)?;
    if runtime.seq_out == u64::MAX {
      retained.continuity.mark_gap();
      return None;
    }
    // The new physical transport cannot receive a sample larger than its
    // negotiated message bound. Do not claim continuity across that drop.
    let frame_limit = self.server_hello.as_ref()?.effective_limits.max_message_bytes as usize;
    if sample.frame_buf.len() > frame_limit {
      retained.continuity.mark_gap();
      return None;
    }
    let frame = self.frame_sample(sample)?;
    let retained = self.channels.get_mut(&channel_id)?.resume.as_mut()?;
    retained.history.push(frame.clone(), frame_cost).ok()?;
    Some(frame)
  }

  /// Parse a resume acknowledgement for the deliberately single-channel
  /// profile; any other shape cannot mutate a detached state.
  fn resume_ack(msg: &ControlMessage<'_>) -> Option<Option<(u32, u64)>> {
    let CborValue::Array(acks) = msg.fields.get(&45)? else {
      return None;
    };
    if acks.is_empty() {
      return Some(None);
    }
    let [CborValue::Map(entry)] = acks.as_slice() else {
      return None;
    };
    let [(1, CborValue::Unsigned(id)), (2, CborValue::Unsigned(seq))] = entry.as_slice() else {
      return None;
    };
    Some(Some((u32::try_from(*id).ok()?, *seq)))
  }

  async fn claim_resume(
    &mut self,
    registry: &ResumeRegistry,
    frame: &rclweb::DecodedFrame<'_>,
    outcome: &mut Outcome,
  ) -> Option<(resume::Snapshot, Option<(u32, u64)>)> {
    if self.session.ingest_frame(frame).is_err() || frame.sequence != 0 || self.control_seq_in != 0
    {
      let err = ProtocolError::protocol_violation("invalid_resume_entry", 0, 25);
      self.fail_session(outcome, &err);
      return None;
    }
    self.control_seq_in = 1;
    let FramePayload::Control(msg) = &frame.payload else {
      return None;
    };
    let correlation = field_bytes(msg, 2).unwrap_or(&control::ZERO_CORRELATION);
    let reject = |conn: &mut Self, outcome: &mut Outcome, reason| {
      conn.push_control(outcome, &control::resume_result(correlation, Err(reason)));
      outcome.close = true;
    };
    let scheme = field_text(msg, 16).unwrap_or("");
    let token = field_bytes(msg, 17).unwrap_or(&[]);
    if scheme != "token"
      || token.len() > 16_384
      || self.config.auth_mode != crate::auth::AuthMode::Oidc
    {
      reject(self, outcome, "resume_unavailable");
      return None;
    }
    let decision = crate::auth::authenticate(self.config, "token", token);
    if !decision.allow || decision.subject.is_empty() {
      reject(self, outcome, "resume_unavailable");
      return None;
    }
    let Some(hello) = &self.server_hello else {
      reject(self, outcome, "resume_unavailable");
      return None;
    };
    let id = field_bytes(msg, 42).and_then(|id| resume::ResumeId::try_from(id).ok());
    let generation = field_uint(msg, 14);
    let ack = Self::resume_ack(msg);
    let (Some(id), Some(generation), Some(ack)) = (id, generation, ack) else {
      reject(self, outcome, "resume_unavailable");
      return None;
    };
    let binding = resume::Binding::new(self.config, &decision.subject, hello, generation);
    if !binding.matches_wire(&msg.fields) {
      reject(self, outcome, "resume_unavailable");
      return None;
    }
    let snapshot = match registry.claim(&id, &binding, ack).await {
      Ok(snapshot) => snapshot,
      Err(reason) => {
        reject(self, outcome, reason);
        return None;
      }
    };
    self.subject = decision.subject;
    self.resume_id = Some(id);
    self.graph_generation = Some(generation);
    if self.session.prepare_resume_from(&snapshot.prior_session).is_err() {
      // Return the claimed state to the caller for destruction; never leave
      // the native entity disconnected from a task that owns cleanup.
      reject(self, outcome, "resume_unavailable");
    } else {
      let response =
        control::resume_result(correlation, Ok((snapshot.channel_id, snapshot.channel.seq_out)));
      self.push_control(outcome, &response);
    }
    Some((snapshot, ack))
  }

  /// Admit a subscription sample into the write queue with budget policy.
  fn admit_sample(&mut self, sample: SubscriptionSample, queue: &mut SampleWriteQueue) {
    let Some(runtime) = self.channels.get(&sample.channel_id) else {
      return;
    };
    if runtime.kind != OperationKind::TopicSubscribe {
      return;
    }
    let reliable = runtime.reliable;
    let channel_id = sample.channel_id;
    let frame_len = sample.frame_buf.len();
    if reliable {
      if !queue.try_reserve_reliable(frame_len) {
        crate::telemetry::PROCESS_TELEMETRY.add_reliable_queue_drop(1);
        return;
      }
      let Some(frame) = self.frame_sample(sample) else {
        return;
      };
      queue.push_reliable(channel_id, frame);
    } else {
      let Some(frame) = self.frame_sample(sample) else {
        return;
      };
      let before_gap = queue.dispositions.sequence_gap;
      queue.admit_best_effort(channel_id, frame);
      let gap_delta = queue.dispositions.sequence_gap.saturating_sub(before_gap);
      if gap_delta > 0 {
        crate::telemetry::PROCESS_TELEMETRY.add_sequence_gap(gap_delta);
      }
    }
  }

  /// Frame an inbound service request for a ServiceServer channel.
  fn push_service_request(&mut self, outcome: &mut Outcome, request: ServiceRequest) {
    let (priority, channel_id, opid, seq) = {
      let Some(runtime) = self.channels.get_mut(&request.channel_id) else {
        return;
      };
      if runtime.kind != OperationKind::ServiceServer {
        return;
      }
      let priority = runtime.priority;
      let channel_id = request.channel_id;
      let opid = request.operation_id;
      let seq = Self::next_op_seq_out(runtime, opid);
      (priority, channel_id, opid, seq)
    };
    let header = FrameHeader {
      version: 0,
      opcode: OPCODE_SERVICE_REQUEST,
      flags: FLAG_ROS_RELIABLE,
      channel_id,
      sequence: seq,
      source_time_ns: 0,
      priority,
      clock_id: 0,
    };
    self.push_app_frame(outcome, &header, Some(opid), request.payload());
  }

  fn finish_action_goal(
    &mut self,
    channel_id: u32,
    opid: [u8; 16],
    result: Result<Vec<u8>, BackendError>,
    outcome: &mut Outcome,
  ) {
    self.pending_action_goals.remove(&(channel_id, opid));
    let Some(runtime) = self.channels.get_mut(&channel_id) else {
      return;
    };
    match result {
      Ok(payload) => {
        let header = FrameHeader {
          version: 0,
          opcode: OPCODE_ACTION_RESULT,
          flags: FLAG_ROS_RELIABLE,
          channel_id,
          sequence: Self::next_op_seq_out(runtime, opid),
          source_time_ns: 0,
          priority: runtime.priority,
          clock_id: 0,
        };
        self.push_app_frame(outcome, &header, Some(opid), &payload);
      }
      Err(err) => {
        let reply = control::channel_error(channel_id, err.code, &err.message);
        self.push_control(outcome, &reply);
      }
    }
  }

  /// Frame native action receive events for the appropriate browser channel.
  fn push_action_inbound(&mut self, outcome: &mut Outcome, inbound: ActionInbound) {
    let channel_id = inbound.channel_id();
    let (priority, opid, seq, opcode) = {
      let Some(runtime) = self.channels.get_mut(&channel_id) else {
        return;
      };
      let opcode = match (&inbound, runtime.kind) {
        (ActionInbound::Goal { .. }, OperationKind::ActionServer) => OPCODE_ACTION_GOAL,
        (ActionInbound::Cancel { .. }, OperationKind::ActionServer) => OPCODE_ACTION_CANCEL,
        (ActionInbound::Feedback { .. }, OperationKind::ActionClient) => OPCODE_ACTION_FEEDBACK,
        (ActionInbound::Status { .. }, OperationKind::ActionClient) => OPCODE_ACTION_STATUS,
        _ => return,
      };
      let priority = runtime.priority;
      let opid = inbound.operation_id();
      if opcode == OPCODE_ACTION_FEEDBACK
        && !self.pending_action_goals.contains(&(channel_id, opid))
      {
        return;
      }
      let seq = Self::next_op_seq_out(runtime, opid);
      (priority, opid, seq, opcode)
    };
    let header = FrameHeader {
      version: 0,
      opcode,
      flags: FLAG_ROS_RELIABLE,
      channel_id,
      sequence: seq,
      source_time_ns: 0,
      priority,
      clock_id: 0,
    };
    self.push_app_frame(outcome, &header, Some(opid), inbound.payload());
  }

  async fn teardown<B: RosBackend>(&mut self, backend: &B) {
    for (_, runtime) in self.channels.drain() {
      backend.destroy(runtime.entity).await;
    }
  }
}

fn valid_dynamic_hash(hash: &str) -> bool {
  hash != control::RIHS_DEMO
    && rclweb::types::key::validate_scheme_value(rclweb::SCHEME_REP2011_RIHS, hash).is_ok()
}

fn topic_identity_to_verify<'m>(
  msg: &'m ControlMessage<'_>,
  type_name: &str,
  required_scheme: &str,
  demo: &str,
) -> Result<Option<&'m str>, BackendError> {
  let unavailable = || {
    BackendError::schema_unavailable(if required_scheme == rclweb::SCHEME_REP2011_RIHS {
      "schema_unavailable: Jazzy topic requires a REP-2011 RIHS"
    } else {
      "schema_unavailable: Humble topic requires a deployment bundle identity"
    })
  };
  let Some(CborValue::Map(identity)) = msg.fields.get(&3) else {
    return Err(unavailable());
  };
  let get = |key| {
    identity.iter().find_map(|(id, value)| {
      if *id == key
        && let CborValue::Text(text) = value
      {
        Some(text.as_ref())
      } else {
        None
      }
    })
  };
  let scheme = get(1).ok_or_else(unavailable)?;
  let expected = get(2).ok_or_else(unavailable)?;
  if scheme != required_scheme {
    return Err(unavailable());
  }
  if expected == demo {
    return Ok(None);
  }
  let is_frozen_identity = rclweb::schema_identity_for_type(type_name, scheme)
    .ok()
    .flatten()
    .is_some_and(|(_, value)| value == expected);
  Ok((!is_frozen_identity).then_some(expected))
}

fn field_uint(msg: &ControlMessage<'_>, key: u64) -> Option<u64> {
  match msg.fields.get(&key) {
    Some(CborValue::Unsigned(v)) => Some(*v),
    _ => None,
  }
}

fn field_bytes<'m>(msg: &'m ControlMessage<'_>, key: u64) -> Option<&'m [u8]> {
  match msg.fields.get(&key) {
    Some(CborValue::Bytes(b)) => Some(b.as_ref()),
    _ => None,
  }
}

fn field_text<'m>(msg: &'m ControlMessage<'_>, key: u64) -> Option<&'m str> {
  match msg.fields.get(&key) {
    Some(CborValue::Text(t)) => Some(t.as_ref()),
    _ => None,
  }
}

/// CDR body as a `Bytes` subslice of the inbound frame (no payload copy).
fn frame_payload_bytes(inbound: &Bytes, frame: &rclweb::DecodedFrame<'_>) -> Bytes {
  let start = crate::backend::SAMPLE_HEADER_PREFIX + usize::from(frame.extension_len);
  inbound.slice(start..start + frame.payload_len as usize)
}

/// Drive one connection to completion: bootstrap, session, channels, samples.
pub async fn run_connection<T: Transport, B: RosBackend>(
  transport: T,
  backend: &B,
  config: &GatewayConfig,
  active: ActiveTransport,
) {
  run_connection_until(transport, backend, config, active, std::future::pending()).await;
}

pub(crate) async fn run_connection_until<T: Transport, B: RosBackend>(
  transport: T,
  backend: &B,
  config: &GatewayConfig,
  active: ActiveTransport,
  shutdown: impl Future<Output = ()> + Send,
) {
  run_connection_scoped(transport, backend, config, active, shutdown, None).await;
}

pub(crate) async fn run_connection_scoped<T: Transport, B: RosBackend>(
  mut transport: T,
  backend: &B,
  config: &GatewayConfig,
  active: ActiveTransport,
  shutdown: impl Future<Output = ()> + Send,
  registry: Option<&ResumeRegistry>,
) {
  tokio::pin!(shutdown);
  // Deep enough that ROS take rarely blocks on try_send; the write queue is
  // the budgeted latest-wins surface (sample_queue_depth / max_bytes).
  let depth = config.sample_queue_depth.max(1);
  // Opt-in native ingress has its own count bound, independent of the
  // ordinary queue settings; an overflowing producer marks continuity lost.
  let sample_depth = if registry.is_some() { depth.min(8) } else { depth };
  let (mut sample_tx, mut sample_rx) = mpsc::channel::<SubscriptionSample>(sample_depth);
  let mut detached = false;
  let (service_tx, mut service_rx) = mpsc::channel::<ServiceRequest>(depth);
  let (action_tx, mut action_rx) = mpsc::channel::<ActionInbound>(depth);
  let mut write_queue =
    SampleWriteQueue::new(config.sample_queue_depth, config.sample_queue_max_bytes);
  let mut conn = ConnState::new(config, active);
  let mut action_work = FuturesUnordered::new();
  loop {
    tokio::select! {
        () = &mut shutdown => break,
        // Feed queued native events before delivering a terminal result.
        Some(inbound) = action_rx.recv() => {
            let mut outcome = Outcome::default();
            conn.push_action_inbound(&mut outcome, inbound);
            let mut send_failed = false;
            for message in outcome.outbound {
                if transport.send(message).await.is_err() {
                    send_failed = true;
                    break;
                }
            }
            if outcome.close || send_failed {
                break;
            }
        }
        Some((channel_id, opid, cancel, result)) = action_work.next(), if !action_work.is_empty() => {
            if cancel {
                conn.pending_action_cancels.remove(&(channel_id, opid));
                // The native GetResult_Response is the terminal signal. A
                // rejected cancel must not produce a channel-wide failure.
                continue;
            }
            let mut outcome = Outcome::default();
            for _ in 0..depth {
                let Ok(inbound) = action_rx.try_recv() else { break; };
                conn.push_action_inbound(&mut outcome, inbound);
                if outcome.close { break; }
            }
            if !outcome.close {
                conn.finish_action_goal(channel_id, opid, result, &mut outcome);
            }
            let mut send_failed = false;
            for message in outcome.outbound {
                if transport.send(message).await.is_err() {
                    send_failed = true;
                    break;
                }
            }
            if outcome.close || send_failed {
                break;
            }
        }
        inbound = transport.recv() => {
            let Some(Ok(bytes)) = inbound else {
                detached = true;
                break;
            };
            if let Some(registry) = registry
                && conn.session.phase().in_selected_plane()
                && let Ok(frame) = parse_frame(&bytes, Some(&conn.frame_options))
                && matches!(&frame.payload, FramePayload::Control(msg) if msg.kind == CONTROL_KIND_SESSION_RESUME)
            {
                let mut outcome = Outcome::default();
                let snapshot = conn.claim_resume(registry, &frame, &mut outcome).await;
                let mut replay = Vec::new();
                if let Some((snapshot, ack)) = snapshot {
                    sample_tx = snapshot.sample_sender;
                    sample_rx = snapshot.samples;
                    let channel_id = snapshot.channel_id;
                    let channel = snapshot.channel;
                    if !outcome.close {
                        let retained = channel.resume.as_ref().expect("detached subscription");
                        match retained.history.after(ack.map(|(_, seq)| seq)) {
                            Ok(frames) => replay.extend(frames.cloned()),
                            Err(_) => outcome.close = true, // must have been rejected before claim
                        }
                    }
                    conn.channels.insert(channel_id, channel);
                }
                let mut failed = false;
                for bytes in outcome.outbound {
                    if transport.send(bytes).await.is_err() {
                        failed = true;
                        break;
                    }
                }
                if outcome.close || failed {
                    // If the accepted result itself did not arrive, a new
                    // transport may retry within a fresh bounded detach window.
                    detached = failed && !outcome.close;
                    break;
                }
                for original in replay {
                    let mut bytes = bytes::BytesMut::from(original.as_ref());
                    let flag_bytes: [u8; 2] = [bytes[2], bytes[3]];
                    let flags = u16::from_be_bytes(flag_bytes) | FLAG_RETAINED;
                    bytes[2..4].copy_from_slice(&flags.to_be_bytes());
                    if transport.send(bytes.freeze()).await.is_err() {
                        detached = true;
                        break;
                    }
                }
                if detached { break; }
                continue;
            }
            let offer_resume = registry.is_some() && backend.supports_tracked_subscription();
            let mut outcome = conn
                .handle_inbound(&bytes, backend, &sample_tx, &service_tx, &action_tx, offer_resume)
                .await;
            if let Some(work) = outcome.action_work.take() {
                action_work.push(async move {
                    let result = if work.cancel {
                        backend.cancel_action(work.entity, work.operation_id, work.payload).await
                    } else {
                        backend.send_action_goal(work.entity, work.operation_id, work.payload).await
                    };
                    (work.channel_id, work.operation_id, work.cancel, result)
                });
            }
            let mut send_failed = false;
            for message in outcome.outbound {
                if transport.send(message).await.is_err() {
                    send_failed = true;
                    break;
                }
            }
            if outcome.close || send_failed {
                detached = send_failed && !outcome.close;
                break;
            }
            if flush_write_queue(&mut transport, &mut write_queue)
                .await
                .is_err()
            {
                break;
            }
        }
        sample = sample_rx.recv() => {
            let Some(sample) = sample else {
                break;
            };
            if conn.channels.get(&sample.channel_id).is_some_and(|c| c.resume.is_some()) {
                if let Some(bytes) = conn.retain_live_sample(sample)
                    && transport.send(bytes).await.is_err()
                {
                    detached = true;
                    break;
                }
                continue;
            }
            conn.admit_sample(sample, &mut write_queue);
            if flush_write_queue(&mut transport, &mut write_queue)
                .await
                .is_err()
            {
                break;
            }
        }
        request = service_rx.recv() => {
            let Some(request) = request else {
                break;
            };
            let mut outcome = Outcome::default();
            conn.push_service_request(&mut outcome, request);
            let mut send_failed = false;
            for message in outcome.outbound {
                if transport.send(message).await.is_err() {
                    send_failed = true;
                    break;
                }
            }
            if outcome.close || send_failed {
                break;
            }
        }

    }
  }
  drop(action_work);
  let _ = tokio::time::timeout(std::time::Duration::from_secs(1), transport.close()).await;
  // A detached native owner must not keep the old TCP socket alive. Chromium
  // waits for the close handshake and underlying transport to finish.
  drop(transport);
  if detached
    && let Some(registry) = registry
    && let Some(id) = conn.resume_id
    && let Some(hello) = &conn.server_hello
    && let Some(graph) = conn.graph_generation
    && conn.session.phase().is_ready()
    && conn.channels.len() == 1
  {
    let binding = resume::Binding::new(config, &conn.subject, hello, graph);
    let deadline = tokio::time::Instant::now() + resume::GRACE;
    if let Some((generation, mut claimant)) = registry.detach(id, binding, deadline) {
      loop {
        tokio::select! {
          biased;
          () = &mut shutdown => break,
          () = tokio::time::sleep_until(deadline) => break,
          claim = &mut claimant => {
            if let Ok(claim) = claim {
              // Frames already accepted by the bounded native inbox are
              // part of the retained suffix at handoff, not a live frame.
              for _ in 0..sample_depth {
                let Ok(sample) = sample_rx.try_recv() else { break; };
                conn.retain_live_sample(sample);
              }
              let (&channel_id, channel) = conn.channels.iter().next().expect("one channel");
              let Some(retained) = &channel.resume else {
                let _ = claim.answer.send(Err("resume_unavailable"));
                break;
              };
              let cursor = claim.ack.map(|(_, seq)| seq);
              let valid_channel = claim.ack.is_none_or(|(id, _)| id == channel_id);
              let complete = !retained.continuity.has_gap() && retained.history.after(cursor).is_ok();
              if !valid_channel || !complete || tokio::time::Instant::now() >= deadline {
                let _ = claim.answer.send(Err("resume_gap_or_expired"));
                break;
              }
              let snapshot = resume::Snapshot {
                prior_session: conn.session.clone(),
                channel_id,
                channel: conn.channels.remove(&channel_id).expect("one channel"),
                samples: sample_rx,
                sample_sender: sample_tx,
              };
              if let Err(Ok(snapshot)) = claim.answer.send(Ok(snapshot)) {
                backend.destroy(snapshot.channel.entity).await;
              }
              registry.remove(&id, generation);
              return;
            }
            break;
          }
          Some(sample) = sample_rx.recv() => { conn.retain_live_sample(sample); }
        }
      }
      registry.remove(&id, generation);
    }
  }
  conn.teardown(backend).await;
}

async fn flush_write_queue<T: Transport>(
  transport: &mut T,
  write_queue: &mut SampleWriteQueue,
) -> Result<(), ()> {
  while let Some(frame) = write_queue.pop_front() {
    if transport.send(frame).await.is_err() {
      return Err(());
    }
    write_queue.record_delivered();
    crate::telemetry::PROCESS_TELEMETRY.add_delivered(1);
  }
  Ok(())
}
