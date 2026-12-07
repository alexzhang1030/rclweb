//! Explicitly owned native ROS contexts in an existing application server.

use super::RclBackend;
use crate::backend::BackendError;
use crate::config::{ActiveTransport, GatewayConfig, support_row_from_env};
use crate::connection::{Transport, TransportError, run_connection_scoped};
use crate::resume::ResumeRegistry;
use crate::ws::{WsTransport, gateway_headers};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{RwLock, Semaphore, watch};

pub(super) struct SessionScope {
  pub(super) closing: watch::Sender<bool>,
  pub(super) sessions: RwLock<()>,
  pub(super) shadow_slot: Arc<Semaphore>,
  resume: Option<ResumeRegistry>,
}

impl SessionScope {
  fn close(&self) {
    self.closing.send_replace(true);
  }
}

#[derive(Clone)]
struct RouteState {
  config: Arc<GatewayConfig>,
  backend: Weak<RclBackend>,
  scope: Arc<SessionScope>,
}

/// Owns one native ROS context, node, and attachment thread.
///
/// The host chooses where to mount the session router and how to run its
/// listener. Routers do not keep the native runtime alive. Call [Self::shutdown]
/// for orderly connection teardown and to wait for native resources to finish.
/// Dropping the owner also signals connections to shut down, but does not wait
/// for connection tasks still holding the backend.
pub struct EmbeddedRosRuntime {
  pub(super) backend: Option<Arc<RclBackend>>,
  pub(super) config: Arc<GatewayConfig>,
  pub(super) scope: Arc<SessionScope>,
}

impl EmbeddedRosRuntime {
  /// Start one named attachment in the configured domain using the host's ROS environment.
  /// This synchronously waits for the native node to initialize; call on a blocking
  /// thread if startup must not block an async executor.
  pub fn start(node_name: &str, config: GatewayConfig) -> Result<Self, BackendError> {
    let active_row = support_row_from_env().map_err(|message| BackendError::new(13, message))?;
    if config.support_row != active_row {
      return Err(BackendError::new(
        13,
        format!(
          "configured support row {} does not match ROS environment {}",
          config.support_row.id, active_row.id
        ),
      ));
    }
    let backend = Arc::new(RclBackend::spawn_named(config.domain_id, node_name)?);
    let (closing, _) = watch::channel(false);
    let resume = ResumeRegistry::permits(&config).then(ResumeRegistry::default);
    Ok(Self {
      backend: Some(backend),
      config: Arc::new(config),
      scope: Arc::new(SessionScope {
        closing,
        sessions: RwLock::new(()),
        shadow_slot: Arc::new(Semaphore::new(1)),
        resume,
      }),
    })
  }

  /// Build a WebSocket-only router, mountable on an existing Axum listener.
  /// This does not bind a port or mount operations routes.
  pub fn session_router(&self) -> Router {
    let state = RouteState {
      config: Arc::clone(&self.config),
      backend: Arc::downgrade(self.backend.as_ref().expect("owned backend")),
      scope: Arc::clone(&self.scope),
    };
    Router::new()
      .route("/ws", get(upgrade))
      .layer(middleware::from_fn_with_state(Arc::clone(&self.config), gateway_headers))
      .with_state(state)
  }

  /// Stop admitting upgrades; close this runtime's sessions and join its native
  /// attachment. Sibling runtimes and the host listener are not stopped.
  pub async fn shutdown(mut self) -> Result<(), tokio::task::JoinError> {
    self.scope.close();
    let _idle = self.scope.sessions.write().await;
    let backend = self.backend.take();
    tokio::task::spawn_blocking(move || drop(backend)).await
  }
}

impl Drop for EmbeddedRosRuntime {
  fn drop(&mut self) {
    self.scope.close();
  }
}

async fn upgrade(ws: WebSocketUpgrade, State(state): State<RouteState>) -> Response {
  if *state.scope.closing.borrow() {
    return StatusCode::SERVICE_UNAVAILABLE.into_response();
  }
  ws.on_upgrade(move |socket| async move {
    let _session = state.scope.sessions.read().await;
    let closing = state.scope.closing.subscribe();
    if *closing.borrow() {
      return;
    }
    let Some(backend) = state.backend.upgrade() else {
      return;
    };
    let transport = ScopedTransport { websocket: WsTransport { socket }, closing: closing.clone() };
    run_connection_scoped(
      transport,
      backend.as_ref(),
      state.config.as_ref(),
      ActiveTransport::BinaryWebSocket,
      wait_closed(closing),
      state.scope.resume.as_ref(),
    )
    .await;
  })
}

pub(super) async fn wait_closed(mut closing: watch::Receiver<bool>) {
  let _ = closing.wait_for(|closed| *closed).await;
}

struct ScopedTransport {
  websocket: WsTransport,
  closing: watch::Receiver<bool>,
}

impl Transport for ScopedTransport {
  async fn recv(&mut self) -> Option<Result<Bytes, TransportError>> {
    self.websocket.recv().await
  }

  async fn send(&mut self, bytes: Bytes) -> Result<(), TransportError> {
    tokio::select! {
      () = wait_closed(self.closing.clone()) => Err(TransportError { reason: "embedded runtime closed".to_owned() }),
      result = self.websocket.send(bytes) => result,
    }
  }

  async fn close(&mut self) {
    let _ = tokio::time::timeout(Duration::from_secs(1), self.websocket.close()).await;
  }
}
