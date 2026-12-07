//! rcl-backed [`RosBackend`]: one dedicated ROS thread owns every rcl entity
//! and a wait-set loop; async callers talk to it through a command channel
//! and are woken via the guard condition.

use super::rcl::{
  ActionClient, ActionServer, Attachment, GuardCondition, GuardTrigger, SerializedClient,
  SerializedPublisher, SerializedService, SerializedSubscription, TakeBuffer, WaitSet,
};
use super::typesupport::{self, ActionTypeSupport, ServiceTypeSupport};
use crate::adapter::{AdapterProbe, QueueLimits};
use crate::backend::{
  ActionInbound, BackendError, ChannelSpec, EntityId, GraphEndpointInfo, GraphNodeInfo, GraphView,
  RosBackend, ServiceRequest, SubscriptionSample,
};
use crate::config::support_row_from_env;
use bytes::Bytes;
use std::collections::HashMap;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const WAIT_TIMEOUT_NS: i64 = 100_000_000; // 100ms safety wakeup
const SERVICE_CALL_TIMEOUT: Duration = Duration::from_secs(5);
const ACTION_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Topic or service name → type names, as returned by graph queries.
pub type GraphTopics = Vec<(String, Vec<String>)>;

#[allow(dead_code)]
enum Command {
  CreateSubscription {
    spec: ChannelSpec,
    sink: mpsc::Sender<SubscriptionSample>,
    reply: oneshot::Sender<Result<EntityId, BackendError>>,
  },
  CreatePublisher {
    spec: ChannelSpec,
    reply: oneshot::Sender<Result<EntityId, BackendError>>,
  },
  Publish {
    entity: EntityId,
    payload: Bytes,
    reply: oneshot::Sender<Result<(), BackendError>>,
  },
  CreateClient {
    spec: ChannelSpec,
    reply: oneshot::Sender<Result<EntityId, BackendError>>,
  },
  CreateService {
    spec: ChannelSpec,
    sink: mpsc::Sender<ServiceRequest>,
    reply: oneshot::Sender<Result<EntityId, BackendError>>,
  },
  Call {
    entity: EntityId,
    operation_id: [u8; 16], // wire correlation; rcl uses rmw request ids internally
    request: Bytes,
    reply: oneshot::Sender<Result<Vec<u8>, BackendError>>,
  },
  SendServiceResponse {
    entity: EntityId,
    operation_id: [u8; 16],
    response: Bytes,
    reply: oneshot::Sender<Result<(), BackendError>>,
  },
  CreateActionClient {
    spec: ChannelSpec,
    reply: oneshot::Sender<Result<EntityId, BackendError>>,
  },
  SendActionGoal {
    entity: EntityId,
    operation_id: [u8; 16],
    request: Bytes,
    reply: oneshot::Sender<Result<Vec<u8>, BackendError>>,
  },
  CancelAction {
    entity: EntityId,
    operation_id: [u8; 16],
    request: Bytes,
    reply: oneshot::Sender<Result<Vec<u8>, BackendError>>,
  },
  CreateActionServer {
    spec: ChannelSpec,
    sink: mpsc::Sender<ActionInbound>,
    reply: oneshot::Sender<Result<EntityId, BackendError>>,
  },
  SendActionFeedback {
    entity: EntityId,
    operation_id: [u8; 16],
    payload: Bytes,
    reply: oneshot::Sender<Result<(), BackendError>>,
  },
  SendActionResult {
    entity: EntityId,
    operation_id: [u8; 16],
    payload: Bytes,
    reply: oneshot::Sender<Result<(), BackendError>>,
  },
  SendActionStatus {
    entity: EntityId,
    reply: oneshot::Sender<Result<(), BackendError>>,
  },
  Destroy {
    entity: EntityId,
    reply: oneshot::Sender<()>,
  },
  GraphTopics {
    reply: oneshot::Sender<Result<GraphTopics, BackendError>>,
  },
  GraphView {
    reply: oneshot::Sender<Result<GraphView, BackendError>>,
  },
}

/// Handle to the ROS attachment thread (see module docs).
pub struct RclBackend {
  commands: Option<SyncSender<Command>>,
  trigger: GuardTrigger,
  thread: Option<JoinHandle<()>>,
}

impl RclBackend {
  /// Initialize rcl on `domain_id` and start the attachment thread.
  pub fn spawn(domain_id: u8) -> Result<Self, BackendError> {
    Self::spawn_named(domain_id, &format!("rclwebd_{}", std::process::id()))
  }

  pub(super) fn spawn_named(domain_id: u8, node_name: &str) -> Result<Self, BackendError> {
    if node_name.is_empty() || node_name.as_bytes().contains(&0) {
      return Err(BackendError::new(13, "invalid ROS node name"));
    }
    let node_name = node_name.to_owned();
    let capacity = usize::try_from(QueueLimits::default().command_capacity).unwrap_or(1024);
    let (command_tx, command_rx) = sync_channel::<Command>(capacity);
    let (init_tx, init_rx) = sync_channel::<Result<GuardTrigger, BackendError>>(1);
    let thread = std::thread::Builder::new()
      .name("rclwebd-ros".to_owned())
      .spawn(move || worker_entry(domain_id, &node_name, &init_tx, &command_rx))
      .map_err(|err| BackendError::new(13, format!("spawn ros thread: {err}")))?;
    let trigger = match init_rx.recv() {
      Ok(Ok(trigger)) => trigger,
      Ok(Err(err)) => {
        let _ = thread.join();
        return Err(err);
      }
      Err(_) => {
        let _ = thread.join();
        return Err(BackendError::new(13, "ros thread died during init"));
      }
    };
    Ok(Self { commands: Some(command_tx), trigger, thread: Some(thread) })
  }

  fn send(&self, command: Command) -> Result<(), BackendError> {
    let sender = self.commands.as_ref().expect("backend used after shutdown");
    sender.send(command).map_err(|_| BackendError::new(13, "ros thread stopped"))?;
    self.trigger.trigger();
    Ok(())
  }

  async fn await_reply<T>(rx: oneshot::Receiver<T>) -> Result<T, BackendError> {
    rx.await.map_err(|_| BackendError::new(13, "ros thread dropped reply"))
  }

  /// Graph query evidence surface: visible topics with their types.
  pub async fn graph_topics(&self) -> Result<GraphTopics, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::GraphTopics { reply })?;
    Self::await_reply(rx).await?
  }
}

impl RosBackend for RclBackend {
  async fn create_subscription(
    &self,
    spec: &ChannelSpec,
    sink: mpsc::Sender<SubscriptionSample>,
  ) -> Result<EntityId, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CreateSubscription { spec: spec.clone(), sink, reply })?;
    Self::await_reply(rx).await?
  }

  async fn create_publisher(&self, spec: &ChannelSpec) -> Result<EntityId, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CreatePublisher { spec: spec.clone(), reply })?;
    Self::await_reply(rx).await?
  }

  async fn publish(&self, entity: EntityId, payload: Bytes) -> Result<(), BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::Publish { entity, payload, reply })?;
    Self::await_reply(rx).await?
  }

  async fn destroy(&self, entity: EntityId) {
    let (reply, rx) = oneshot::channel();
    if self.send(Command::Destroy { entity, reply }).is_ok() {
      let _ = rx.await;
    }
  }

  async fn create_client(&self, spec: &ChannelSpec) -> Result<EntityId, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CreateClient { spec: spec.clone(), reply })?;
    Self::await_reply(rx).await?
  }

  async fn create_service(
    &self,
    spec: &ChannelSpec,
    sink: mpsc::Sender<ServiceRequest>,
  ) -> Result<EntityId, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CreateService { spec: spec.clone(), sink, reply })?;
    Self::await_reply(rx).await?
  }

  async fn call(
    &self,
    entity: EntityId,
    operation_id: [u8; 16],
    request: Bytes,
  ) -> Result<Vec<u8>, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::Call { entity, operation_id, request, reply })?;
    Self::await_reply(rx).await?
  }

  async fn send_service_response(
    &self,
    entity: EntityId,
    operation_id: [u8; 16],
    response: Bytes,
  ) -> Result<(), BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::SendServiceResponse { entity, operation_id, response, reply })?;
    Self::await_reply(rx).await?
  }

  async fn create_action_client(&self, spec: &ChannelSpec) -> Result<EntityId, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CreateActionClient { spec: spec.clone(), reply })?;
    Self::await_reply(rx).await?
  }

  async fn create_action_server(
    &self,
    spec: &ChannelSpec,
    sink: mpsc::Sender<ActionInbound>,
  ) -> Result<EntityId, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CreateActionServer { spec: spec.clone(), sink, reply })?;
    Self::await_reply(rx).await?
  }

  async fn send_action_goal(
    &self,
    entity: EntityId,
    operation_id: [u8; 16],
    request: Bytes,
  ) -> Result<Vec<u8>, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::SendActionGoal { entity, operation_id, request, reply })?;
    Self::await_reply(rx).await?
  }

  async fn cancel_action(
    &self,
    entity: EntityId,
    operation_id: [u8; 16],
    request: Bytes,
  ) -> Result<Vec<u8>, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::CancelAction { entity, operation_id, request, reply })?;
    Self::await_reply(rx).await?
  }

  async fn send_action_feedback(
    &self,
    entity: EntityId,
    operation_id: [u8; 16],
    payload: Bytes,
  ) -> Result<(), BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::SendActionFeedback { entity, operation_id, payload, reply })?;
    Self::await_reply(rx).await?
  }

  async fn send_action_result(
    &self,
    entity: EntityId,
    operation_id: [u8; 16],
    payload: Bytes,
  ) -> Result<(), BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::SendActionResult { entity, operation_id, payload, reply })?;
    Self::await_reply(rx).await?
  }

  async fn send_action_status(
    &self,
    entity: EntityId,
    _operation_id: [u8; 16],
    _payload: Bytes,
  ) -> Result<(), BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::SendActionStatus { entity, reply })?;
    Self::await_reply(rx).await?
  }

  async fn graph_view(&self) -> Result<GraphView, BackendError> {
    let (reply, rx) = oneshot::channel();
    self.send(Command::GraphView { reply })?;
    Self::await_reply(rx).await?
  }
}

impl Drop for RclBackend {
  fn drop(&mut self) {
    // Disconnect the command channel, wake the wait loop, join.
    self.commands = None;
    self.trigger.trigger();
    if let Some(thread) = self.thread.take() {
      let _ = thread.join();
    }
  }
}

struct SubscriptionEntry {
  entity: EntityId,
  channel_id: u32,
  subscription: SerializedSubscription,
  sink: mpsc::Sender<SubscriptionSample>,
}

struct ClientEntry {
  client: SerializedClient,
  service_ts: ServiceTypeSupport,
}

struct ServiceEntry {
  channel_id: u32,
  service: SerializedService,
  service_ts: ServiceTypeSupport,
  sink: mpsc::Sender<ServiceRequest>,
  pending: HashMap<[u8; 16], super::ffi::bindings::rmw_request_id_t>,
  next_opid: u64,
}

struct ActionClientEntry {
  client: ActionClient,
  action_ts: ActionTypeSupport,
}

/// Goal handle is owned by the rcl action server until `fini`.
struct GoalSlot {
  handle: *mut super::ffi::bindings::rcl_action_goal_handle_t,
  pending_result_header: Option<super::ffi::bindings::rmw_request_id_t>,
  result_cdr: Option<Vec<u8>>,
  succeeded: bool,
}

struct ActionServerEntry {
  channel_id: u32,
  server: ActionServer,
  action_ts: ActionTypeSupport,
  sink: mpsc::Sender<ActionInbound>,
  goals: HashMap<[u8; 16], GoalSlot>,
}

struct Worker {
  domain_id: u8,
  attachment: Attachment,
  guard: GuardCondition,
  wait_set: WaitSet,
  take: TakeBuffer,
  next_entity: EntityId,
  subscriptions: Vec<SubscriptionEntry>,
  publishers: HashMap<EntityId, SerializedPublisher>,
  clients: HashMap<EntityId, ClientEntry>,
  services: HashMap<EntityId, ServiceEntry>,
  action_clients: HashMap<EntityId, ActionClientEntry>,
  action_servers: HashMap<EntityId, ActionServerEntry>,
}

fn worker_entry(
  domain_id: u8,
  node_name: &str,
  init_tx: &SyncSender<Result<GuardTrigger, BackendError>>,
  commands: &std::sync::mpsc::Receiver<Command>,
) {
  let mut worker = match Worker::init(domain_id, node_name) {
    Ok(worker) => {
      let _ = init_tx.send(Ok(worker.guard.trigger_handle()));
      worker
    }
    Err(err) => {
      let _ = init_tx.send(Err(err));
      return;
    }
  };
  worker.run(commands);
  worker.teardown();
}

fn map_rcl_error(err: super::rcl::RclError) -> BackendError {
  BackendError::new(13, err.message)
}

fn map_pump_error(err: BackendError) -> super::rcl::RclError {
  super::rcl::RclError { ret: i32::from(err.code), message: err.message }
}

fn check_adapter_probe() -> Result<(), BackendError> {
  // Same resolution as main.rs (explicit row wins, else derived from the
  // sourced env — ADR 0018) so the probe and SessionReady agree.
  let row = support_row_from_env().map_err(|message| BackendError::new(13, message))?;
  let compiled_distro = env!("RCLWEBD_COMPILED_ROS_DISTRO");
  if row.ros_distro != compiled_distro {
    return Err(BackendError::new(
      13,
      format!(
        "ROS ABI mismatch: built for {compiled_distro}, runtime row {} requires {}",
        row.id, row.ros_distro
      ),
    ));
  }
  let distro = std::env::var("ROS_DISTRO").unwrap_or_else(|_| row.ros_distro.to_owned());
  // Unset RMW_IMPLEMENTATION makes the rmw_implementation shim load the
  // distro default (Fast DDS), so probe that — CY/ZN rows must set the env
  // explicitly or the probe fails instead of silently running Fast DDS.
  let rmw = std::env::var("RMW_IMPLEMENTATION").unwrap_or_else(|_| "rmw_fastrtps_cpp".to_owned());
  let probe = AdapterProbe::for_row(row.id, &distro, &rmw);
  if let Err(status) = probe.check_compatible(row.id, row.ros_distro, row.rmw_identifier) {
    return Err(BackendError::new(
      status.wire_code(),
      format!(
        "adapter_profile_mismatch: support_row={} ros_distro={} rmw={} probe={:?}",
        row.id, distro, rmw, probe
      ),
    ));
  }
  eprintln!(
    "rclwebd: adapter probe ok — row={} distro={} rmw={} abi={}",
    probe.support_row_id, probe.ros_distro, probe.rmw_implementation, probe.abi_version
  );
  Ok(())
}

impl Worker {
  fn init(domain_id: u8, node_name: &str) -> Result<Self, BackendError> {
    check_adapter_probe()?;
    let mut attachment =
      Attachment::init(usize::from(domain_id), node_name).map_err(map_rcl_error)?;
    let guard = GuardCondition::create(&mut attachment).map_err(map_rcl_error)?;
    let wait_set = WaitSet::new(attachment.context_ptr(), 4, 0, 4, 1).map_err(map_rcl_error)?;
    let take = TakeBuffer::new().map_err(map_rcl_error)?;
    Ok(Self {
      domain_id,
      attachment,
      guard,
      wait_set,
      take,
      next_entity: 0,
      subscriptions: Vec::new(),
      publishers: HashMap::new(),
      clients: HashMap::new(),
      services: HashMap::new(),
      action_clients: HashMap::new(),
      action_servers: HashMap::new(),
    })
  }

  fn run(&mut self, commands: &std::sync::mpsc::Receiver<Command>) {
    loop {
      if !self.drain_commands(commands) {
        return;
      }
      if let Err(err) = self.wait_and_pump() {
        eprintln!("rclwebd ros thread: {err}");
        return;
      }
    }
  }

  fn drain_commands(&mut self, commands: &std::sync::mpsc::Receiver<Command>) -> bool {
    loop {
      match commands.try_recv() {
        Ok(command) => self.handle(commands, command),
        Err(std::sync::mpsc::TryRecvError::Empty) => return true,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => return false,
      }
    }
  }

  fn allocate(&mut self) -> EntityId {
    self.next_entity += 1;
    self.next_entity
  }

  fn handle(&mut self, commands: &std::sync::mpsc::Receiver<Command>, command: Command) {
    match command {
      Command::CreateSubscription { spec, sink, reply } => {
        let _ = reply.send(self.create_subscription(&spec, sink));
      }
      Command::CreatePublisher { spec, reply } => {
        let _ = reply.send(self.create_publisher(&spec));
      }
      Command::Publish { entity, payload, reply } => {
        let result = match self.publishers.get_mut(&entity) {
          Some(publisher) => publisher.publish(&payload).map_err(map_rcl_error),
          None => Err(BackendError::new(13, "unknown publisher entity")),
        };
        let _ = reply.send(result);
      }
      Command::CreateClient { spec, reply } => {
        let _ = reply.send(self.create_client(&spec));
      }
      Command::CreateService { spec, sink, reply } => {
        let _ = reply.send(self.create_service(&spec, sink));
      }
      Command::Call { entity, operation_id: _, request, reply } => {
        let result = self.call_client(commands, entity, &request);
        let _ = reply.send(result);
      }
      Command::SendServiceResponse { entity, operation_id, response, reply } => {
        let result = self.send_service_response(entity, operation_id, &response);
        let _ = reply.send(result);
      }
      Command::CreateActionClient { spec, reply } => {
        let _ = reply.send(self.create_action_client(&spec));
      }
      Command::CreateActionServer { spec, sink, reply } => {
        let _ = reply.send(self.create_action_server(&spec, sink));
      }
      Command::SendActionGoal { entity, operation_id, request, reply } => {
        let result = self.send_action_goal(commands, entity, operation_id, &request);
        let _ = reply.send(result);
      }
      Command::CancelAction { entity, operation_id, request: _, reply } => {
        let result = self.cancel_action(entity, operation_id);
        let _ = reply.send(result);
      }
      Command::SendActionFeedback { entity, operation_id, payload, reply } => {
        let result = self.send_action_feedback(entity, operation_id, &payload);
        let _ = reply.send(result);
      }
      Command::SendActionResult { entity, operation_id, payload, reply } => {
        let result = self.send_action_result(entity, operation_id, &payload);
        let _ = reply.send(result);
      }
      Command::SendActionStatus { entity, reply } => {
        let result = self.send_action_status(entity);
        let _ = reply.send(result);
      }
      Command::Destroy { entity, reply } => {
        self.destroy_entity(entity);
        let _ = reply.send(());
      }
      Command::GraphTopics { reply } => {
        let _ = reply.send(self.graph_topics());
      }
      Command::GraphView { reply } => {
        let _ = reply.send(self.build_graph_view());
      }
    }
  }

  fn graph_topics(&mut self) -> Result<GraphTopics, BackendError> {
    self.attachment.topic_names_and_types().map_err(map_rcl_error)
  }

  fn build_graph_view(&mut self) -> Result<GraphView, BackendError> {
    let topics = self.attachment.topic_names_and_types().map_err(map_rcl_error)?;
    let services = self.attachment.service_names_and_types().map_err(map_rcl_error)?;
    let node_id = {
      let mut id = [0u8; 16];
      id[15] = 1;
      id.to_vec()
    };
    let node = GraphNodeInfo {
      id: node_id.clone(),
      name: format!("rclwebd_{}", std::process::id()),
      namespace: None,
      domain_id: self.domain_id,
    };
    let mut endpoints = Vec::new();
    let mut index = 0usize;
    for (name, types) in topics {
      let type_name = types.into_iter().next().unwrap_or_else(|| "std_msgs/msg/String".to_owned());
      let mut eid = [0u8; 16];
      let n = (index as u64).saturating_add(1);
      eid[8..].copy_from_slice(&n.to_be_bytes());
      endpoints.push(GraphEndpointInfo {
        id: eid.to_vec(),
        node_id: node_id.clone(),
        name,
        kind: 0,
        type_name,
        domain_id: self.domain_id,
      });
      index += 1;
    }
    for (name, types) in services {
      let type_name = types.into_iter().next().unwrap_or_else(|| "std_msgs/srv/Empty".to_owned());
      let mut eid = [0u8; 16];
      let n = (index as u64).saturating_add(1);
      eid[8..].copy_from_slice(&n.to_be_bytes());
      endpoints.push(GraphEndpointInfo {
        id: eid.to_vec(),
        node_id: node_id.clone(),
        name,
        kind: 2,
        type_name,
        domain_id: self.domain_id,
      });
      index += 1;
    }
    Ok(GraphView { nodes: vec![node], endpoints })
  }

  fn create_subscription(
    &mut self,
    spec: &ChannelSpec,
    sink: mpsc::Sender<SubscriptionSample>,
  ) -> Result<EntityId, BackendError> {
    let Some(msg_ts) = typesupport::message_type_support(&spec.type_name) else {
      return Err(BackendError::new(10, format!("no dynamic typesupport for {}", spec.type_name)));
    };
    let subscription =
      SerializedSubscription::create(&mut self.attachment, &spec.topic, msg_ts.handle, &spec.qos)
        .map_err(map_rcl_error)?;
    let entity = self.allocate();
    self.subscriptions.push(SubscriptionEntry {
      entity,
      channel_id: spec.channel_id,
      subscription,
      sink,
    });
    Ok(entity)
  }

  fn create_publisher(&mut self, spec: &ChannelSpec) -> Result<EntityId, BackendError> {
    let Some(msg_ts) = typesupport::message_type_support(&spec.type_name) else {
      return Err(BackendError::new(10, format!("no dynamic typesupport for {}", spec.type_name)));
    };
    let publisher =
      SerializedPublisher::create(&mut self.attachment, &spec.topic, msg_ts.handle, &spec.qos)
        .map_err(map_rcl_error)?;
    let entity = self.allocate();
    self.publishers.insert(entity, publisher);
    Ok(entity)
  }

  fn create_client(&mut self, spec: &ChannelSpec) -> Result<EntityId, BackendError> {
    let Some(service_ts) = typesupport::service_type_support(&spec.type_name) else {
      return Err(BackendError::new(10, format!("no dynamic typesupport for {}", spec.type_name)));
    };
    let client = SerializedClient::create(&mut self.attachment, &spec.topic, service_ts, &spec.qos)
      .map_err(map_rcl_error)?;
    let entity = self.allocate();
    self.clients.insert(entity, ClientEntry { client, service_ts });
    Ok(entity)
  }

  fn create_service(
    &mut self,
    spec: &ChannelSpec,
    sink: mpsc::Sender<ServiceRequest>,
  ) -> Result<EntityId, BackendError> {
    let Some(service_ts) = typesupport::service_type_support(&spec.type_name) else {
      return Err(BackendError::new(10, format!("no dynamic typesupport for {}", spec.type_name)));
    };
    let service =
      SerializedService::create(&mut self.attachment, &spec.topic, service_ts, &spec.qos)
        .map_err(map_rcl_error)?;
    let entity = self.allocate();
    self.services.insert(
      entity,
      ServiceEntry {
        channel_id: spec.channel_id,
        service,
        service_ts,
        sink,
        pending: HashMap::new(),
        next_opid: 0,
      },
    );
    Ok(entity)
  }

  fn create_action_client(&mut self, spec: &ChannelSpec) -> Result<EntityId, BackendError> {
    let Some(action_ts) = typesupport::action_type_support(&spec.type_name) else {
      return Err(BackendError::new(10, format!("no dynamic typesupport for {}", spec.type_name)));
    };
    let client = ActionClient::create(&mut self.attachment, &spec.topic, action_ts, &spec.qos)
      .map_err(map_rcl_error)?;
    let entity = self.allocate();
    self.action_clients.insert(entity, ActionClientEntry { client, action_ts });
    Ok(entity)
  }

  fn create_action_server(
    &mut self,
    spec: &ChannelSpec,
    sink: mpsc::Sender<ActionInbound>,
  ) -> Result<EntityId, BackendError> {
    let Some(action_ts) = typesupport::action_type_support(&spec.type_name) else {
      return Err(BackendError::new(10, format!("no dynamic typesupport for {}", spec.type_name)));
    };
    let server = ActionServer::create(&mut self.attachment, &spec.topic, action_ts, &spec.qos)
      .map_err(map_rcl_error)?;
    let entity = self.allocate();
    self.action_servers.insert(
      entity,
      ActionServerEntry {
        channel_id: spec.channel_id,
        server,
        action_ts,
        sink,
        goals: HashMap::new(),
      },
    );
    Ok(entity)
  }

  fn call_client(
    &mut self,
    commands: &std::sync::mpsc::Receiver<Command>,
    entity: EntityId,
    request: &[u8],
  ) -> Result<Vec<u8>, BackendError> {
    let client_entry = self
      .clients
      .remove(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown service client entity"))?;
    let request_ts = client_entry.service_ts.request;
    let response_ts = client_entry.service_ts.response;
    let context = self.attachment.context_ptr();
    let guard_ptr = self.guard.raw();
    let result = client_entry
      .client
      .call_with_pump(
        context,
        guard_ptr,
        request_ts,
        response_ts,
        request,
        SERVICE_CALL_TIMEOUT,
        || {
          self.drain_commands(commands);
          self.pump_all_services_and_subscriptions().map_err(map_pump_error)
        },
      )
      .map_err(map_rcl_error);
    self.clients.insert(entity, client_entry);
    result
  }

  fn send_service_response(
    &mut self,
    entity: EntityId,
    operation_id: [u8; 16],
    response: &[u8],
  ) -> Result<(), BackendError> {
    let entry = self
      .services
      .get_mut(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown service server entity"))?;
    let header = entry
      .pending
      .remove(&operation_id)
      .ok_or_else(|| BackendError::new(13, "unknown service operation_id"))?;
    entry.service.send_response(entry.service_ts.response, header, response).map_err(map_rcl_error)
  }

  fn send_action_goal(
    &mut self,
    commands: &std::sync::mpsc::Receiver<Command>,
    entity: EntityId,
    operation_id: [u8; 16],
    goal_cdr: &[u8],
  ) -> Result<Vec<u8>, BackendError> {
    let mut entry = self
      .action_clients
      .remove(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown action client entity"))?;
    let action_ts = entry.action_ts;
    let context = self.attachment.context_ptr();
    let guard = self.guard.raw();
    let result = entry
      .client
      .send_goal_result_with_pump(
        context,
        guard,
        &action_ts,
        operation_id,
        goal_cdr,
        ACTION_CALL_TIMEOUT,
        || {
          self.drain_commands(commands);
          self.pump_all_services_and_subscriptions().map_err(map_pump_error)?;
          self.pump_action_servers().map_err(map_pump_error)
        },
      )
      .map_err(map_rcl_error);
    self.action_clients.insert(entity, entry);
    result
  }

  fn cancel_action(
    &mut self,
    entity: EntityId,
    operation_id: [u8; 16],
  ) -> Result<Vec<u8>, BackendError> {
    let entry = self
      .action_clients
      .get_mut(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown action client entity"))?;
    entry
      .client
      .cancel_goal(
        self.attachment.context_ptr(),
        self.guard.raw(),
        &entry.action_ts,
        operation_id,
        ACTION_CALL_TIMEOUT,
      )
      .map_err(map_rcl_error)
  }

  fn send_action_feedback(
    &mut self,
    entity: EntityId,
    operation_id: [u8; 16],
    payload: &[u8],
  ) -> Result<(), BackendError> {
    let entry = self
      .action_servers
      .get_mut(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown action server entity"))?;
    if !entry.goals.contains_key(&operation_id) {
      return Err(BackendError::new(13, "unknown action goal operation_id"));
    }
    entry.server.publish_feedback(&entry.action_ts, operation_id, payload).map_err(map_rcl_error)
  }

  fn send_action_result(
    &mut self,
    entity: EntityId,
    operation_id: [u8; 16],
    payload: &[u8],
  ) -> Result<(), BackendError> {
    let entry = self
      .action_servers
      .get_mut(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown action server entity"))?;
    let (handle, pending, already_succeeded) = {
      let slot = entry
        .goals
        .get_mut(&operation_id)
        .ok_or_else(|| BackendError::new(13, "unknown action goal operation_id"))?;
      slot.result_cdr = Some(payload.to_vec());
      (slot.handle, slot.pending_result_header.take(), slot.succeeded)
    };
    if !already_succeeded {
      entry.server.succeed_goal(handle).map_err(map_rcl_error)?;
      if let Some(slot) = entry.goals.get_mut(&operation_id) {
        slot.succeeded = true;
      }
    }
    if let Some(mut header) = pending {
      entry.server.send_result(&entry.action_ts, &mut header, payload).map_err(map_rcl_error)?;
    }
    Ok(())
  }

  fn send_action_status(&mut self, entity: EntityId) -> Result<(), BackendError> {
    let entry = self
      .action_servers
      .get_mut(&entity)
      .ok_or_else(|| BackendError::new(13, "unknown action server entity"))?;
    entry.server.publish_status().map_err(map_rcl_error)
  }

  fn destroy_entity(&mut self, entity: EntityId) {
    if let Some(index) = self.subscriptions.iter().position(|entry| entry.entity == entity) {
      let entry = self.subscriptions.remove(index);
      entry.subscription.fini(&mut self.attachment);
    }
    if let Some(publisher) = self.publishers.remove(&entity) {
      publisher.fini(&mut self.attachment);
    }
    if let Some(entry) = self.clients.remove(&entity) {
      entry.client.fini(&mut self.attachment);
    }
    if let Some(entry) = self.services.remove(&entity) {
      entry.service.fini(&mut self.attachment);
    }
    if let Some(entry) = self.action_clients.remove(&entity) {
      entry.client.fini(&mut self.attachment);
    }
    if let Some(entry) = self.action_servers.remove(&entity) {
      entry.server.fini(&mut self.attachment);
    }
  }

  fn next_operation_id(counter: &mut u64) -> [u8; 16] {
    *counter += 1;
    let mut id = [0u8; 16];
    id[8..].copy_from_slice(&counter.to_be_bytes());
    id
  }

  fn resize_wait_set_if_needed(&mut self) -> Result<(), BackendError> {
    let sub_cap = self.subscriptions.len().max(4);
    let svc_cap = self.services.len().max(4);
    if sub_cap > self.wait_set.subscription_capacity() || svc_cap > self.wait_set.service_capacity()
    {
      let fresh = WaitSet::new(self.attachment.context_ptr(), sub_cap * 2, 0, svc_cap * 2, 1)
        .map_err(map_rcl_error)?;
      let old = std::mem::replace(&mut self.wait_set, fresh);
      old.fini();
    }
    Ok(())
  }

  /// Drain every subscription/service without a wait-set filter. Same-thread
  /// service/action loopback must pump the matching server while the client
  /// call blocks on this thread.
  fn pump_all_services_and_subscriptions(&mut self) -> Result<(), BackendError> {
    let all_subs: Vec<usize> = (0..self.subscriptions.len()).collect();
    self.pump_ready_subscriptions(&all_subs);
    let svc_entities: Vec<EntityId> = self.services.keys().copied().collect();
    let all_svc: Vec<usize> = (0..svc_entities.len()).collect();
    self.pump_ready_services(&svc_entities, &all_svc);
    Ok(())
  }

  fn pump_ready_subscriptions(&mut self, ready: &[usize]) {
    for &index in ready {
      let Some(entry) = self.subscriptions.get_mut(index) else {
        continue;
      };
      loop {
        match entry.subscription.take_serialized(&mut self.take) {
          Ok(true) => {
            let frame_buf = self.take.steal_prefixed_frame();
            let sample = SubscriptionSample::from_prefixed_buffer(entry.channel_id, frame_buf);
            let _ = entry.sink.try_send(sample);
          }
          Ok(false) => break,
          Err(err) => {
            eprintln!("rclwebd take failed: {err}");
            break;
          }
        }
      }
    }
  }

  fn pump_ready_services(&mut self, order: &[EntityId], ready: &[usize]) {
    for &index in ready {
      let Some(&entity) = order.get(index) else {
        continue;
      };
      let Some(entry) = self.services.get_mut(&entity) else {
        continue;
      };
      loop {
        match entry.service.take_request(entry.service_ts.request) {
          Ok(Some((header, cdr))) => {
            let operation_id = Self::next_operation_id(&mut entry.next_opid);
            entry.pending.insert(operation_id, header);
            let request = ServiceRequest::from_payload(entry.channel_id, operation_id, &cdr);
            let _ = entry.sink.try_send(request);
          }
          Ok(None) => break,
          Err(err) => {
            eprintln!("rclwebd service take failed: {err}");
            break;
          }
        }
      }
    }
  }

  fn pump_action_servers(&mut self) -> Result<(), BackendError> {
    let entities: Vec<EntityId> = self.action_servers.keys().copied().collect();
    for entity in entities {
      self.pump_one_action_server(entity);
    }
    Ok(())
  }

  fn pump_one_action_server(&mut self, entity: EntityId) {
    let Some(entry) = self.action_servers.get_mut(&entity) else {
      return;
    };
    loop {
      match entry.server.take_goal(&entry.action_ts) {
        Ok(Some((mut header, uuid, goal_cdr))) => {
          match entry.server.accept_goal(&entry.action_ts, &mut header, uuid) {
            Ok(handle) => {
              entry.goals.insert(
                uuid,
                GoalSlot {
                  handle,
                  pending_result_header: None,
                  result_cdr: None,
                  succeeded: false,
                },
              );
              let inbound = ActionInbound::from_goal_payload(entry.channel_id, uuid, &goal_cdr);
              let _ = entry.sink.try_send(inbound);
            }
            Err(err) => {
              eprintln!("rclwebd action accept_goal failed: {err}");
              break;
            }
          }
        }
        Ok(None) => break,
        Err(err) => {
          eprintln!("rclwebd action take_goal failed: {err}");
          break;
        }
      }
    }

    loop {
      match entry.server.take_result_request(&entry.action_ts) {
        Ok(Some((header, uuid))) => {
          let Some((ready_cdr, handle, already)) = entry.goals.get_mut(&uuid).map(|slot| {
            let ready = slot.result_cdr.clone();
            if ready.is_none() {
              slot.pending_result_header = Some(header);
            } else {
              slot.pending_result_header = None;
            }
            (ready, slot.handle, slot.succeeded)
          }) else {
            eprintln!("rclwebd action GetResult for unknown goal");
            continue;
          };
          let Some(cdr) = ready_cdr else {
            continue;
          };
          if !already {
            if let Err(err) = entry.server.succeed_goal(handle) {
              eprintln!("rclwebd action succeed_goal failed: {err}");
              continue;
            }
            if let Some(slot) = entry.goals.get_mut(&uuid) {
              slot.succeeded = true;
            }
          }
          let mut header = header;
          if let Err(err) = entry.server.send_result(&entry.action_ts, &mut header, &cdr) {
            eprintln!("rclwebd action send_result failed: {err}");
          }
        }
        Ok(None) => break,
        Err(err) => {
          eprintln!("rclwebd action take_result_request failed: {err}");
          break;
        }
      }
    }

    loop {
      match entry.server.take_cancel(&entry.action_ts) {
        Ok(Some((_header, uuid, cdr))) => {
          let inbound = ActionInbound::from_cancel_payload(entry.channel_id, uuid, &cdr);
          let _ = entry.sink.try_send(inbound);
        }
        Ok(None) => break,
        Err(err) => {
          eprintln!("rclwebd action take_cancel failed: {err}");
          break;
        }
      }
    }
  }

  fn wait_and_pump(&mut self) -> Result<(), BackendError> {
    self.resize_wait_set_if_needed()?;
    let sub_handles: Vec<&SerializedSubscription> =
      self.subscriptions.iter().map(|entry| &entry.subscription).collect();
    let svc_entities: Vec<EntityId> = self.services.keys().copied().collect();
    let svc_handles: Vec<&SerializedService> =
      svc_entities.iter().map(|id| &self.services[id].service).collect();
    let ready = self
      .wait_set
      .wait(&sub_handles, &svc_handles, &self.guard, WAIT_TIMEOUT_NS)
      .map_err(map_rcl_error)?;
    drop(sub_handles);
    drop(svc_handles);

    self.pump_ready_subscriptions(&ready.subscriptions);
    self.pump_ready_services(&svc_entities, &ready.services);
    self.pump_action_servers()?;
    Ok(())
  }

  fn teardown(mut self) {
    for entry in self.subscriptions.drain(..) {
      entry.subscription.fini(&mut self.attachment);
    }
    for (_, publisher) in self.publishers.drain() {
      publisher.fini(&mut self.attachment);
    }
    for (_, entry) in self.clients.drain() {
      entry.client.fini(&mut self.attachment);
    }
    for (_, entry) in self.services.drain() {
      entry.service.fini(&mut self.attachment);
    }
    for (_, entry) in self.action_clients.drain() {
      entry.client.fini(&mut self.attachment);
    }
    for (_, entry) in self.action_servers.drain() {
      entry.server.fini(&mut self.attachment);
    }
    self.wait_set.fini();
    self.take.fini();
    self.guard.fini();
    self.attachment.fini();
  }
}
