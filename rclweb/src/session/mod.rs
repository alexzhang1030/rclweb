//! Synchronous session and channel state machine for the R2WP normative subset.
//!
//! Host-agnostic and pure: callers parse bootstrap/frames with [`crate::protocol`]
//! first, then ingest or record-send through [`Session`]. The client connection
//! engine ([`crate::engine`]) and wasm poll ABI ([`crate::host`]) sit above this
//! module (R1-04).
//!
//! ## Model
//!
//! - [`Session::ingest_bootstrap`] / [`Session::ingest_frame`] apply messages
//!   **received from the peer** (`sender = role.peer()`).
//! - [`Session::record_send_bootstrap`] / [`Session::record_send_frame`] apply
//!   messages **this peer is sending** (`sender = role`), so both sides can keep
//!   a consistent connection state (for example a server recording its own
//!   `ChannelReady` before emitting samples).
//!
//! Fresh Authenticate → SessionReady and negotiated SessionResume entry are
//! mutually exclusive. Hosts own credential validation, channel restoration,
//! and replay. This state machine only validates wire order and correlation.

mod channel;
mod replay;
mod state;
mod transition;

#[cfg(test)]
mod tests;

pub use channel::{ChannelEntry, ChannelResult, ChannelState, ChannelTable, OperationKind};
pub use replay::{ReplayError, ReplayHistory};
pub use state::{Role, SessionPhase};
pub use transition::{
  FIELD_BASE_GENERATION, FIELD_CHANNEL_ID, FIELD_CHANNEL_RESULT, FIELD_CORRELATION_ID,
  FIELD_ERROR_SCOPE, FIELD_GRAPH_GENERATION, FIELD_OPERATION_KIND, SessionEffects,
};

use crate::protocol::bootstrap::BootstrapRecord;
use crate::protocol::error::ProtocolError;
use crate::protocol::frame::DecodedFrame;
use transition::{SessionState, apply_bootstrap, apply_frame};

/// Connection/session state machine for one peer role.
#[derive(Debug, Clone)]
pub struct Session {
  inner: SessionState,
}

impl Session {
  /// Create a session for `role`. Both roles start in [`SessionPhase::AwaitClientHello`];
  /// the client must [`Self::record_send_bootstrap`] its ClientHello before expecting
  /// a ServerHello.
  #[must_use]
  pub fn new(role: Role) -> Self {
    Self { inner: SessionState::new(role) }
  }

  #[must_use]
  pub fn phase(&self) -> SessionPhase {
    self.inner.phase
  }

  /// Count all consumed channel IDs, including ones refused or closed.
  #[must_use]
  pub fn consumed_channel_count(&self) -> usize {
    self.inner.channels.consumed_count()
  }

  /// Lifecycle state for `id`; unknown ids are [`ChannelState::Unused`].
  #[must_use]
  pub fn channel_state(&self, id: u32) -> ChannelState {
    self.inner.channels.state(id)
  }

  #[must_use]
  pub fn selected_wire_version(&self) -> Option<u8> {
    self.inner.selected_wire_version
  }

  /// Last accepted graph generation, if any GraphSnapshot/Delta has landed.
  #[must_use]
  pub fn graph_generation(&self) -> Option<u64> {
    self.inner.graph_generation
  }

  /// Stage the prior ready session's consumed-channel ledger for a resume
  /// response, without granting any channel access. The host must first
  /// authenticate the previous session and independently validate cursors.
  /// After an accepted, correlated result only explicitly resumed active
  /// topic subscriptions become usable; all other consumed IDs stay retired.
  pub fn prepare_resume_from(&mut self, prior: &Self) -> Result<(), ProtocolError> {
    if self.inner.phase != SessionPhase::SelectedAwaitResumeResult
      || prior.inner.phase != SessionPhase::Ready
      || self.inner.role != prior.inner.role
      || self.inner.resume_source.is_some()
    {
      return Err(ProtocolError::protocol_violation("session_resume_source_invalid", 0, 25));
    }
    self.inner.resume_source = Some((prior.inner.channels.clone(), prior.inner.graph_generation));
    Ok(())
  }

  /// Apply a bootstrap record received from the peer.
  pub fn ingest_bootstrap(
    &mut self,
    record: &BootstrapRecord,
  ) -> Result<SessionEffects, ProtocolError> {
    let sender = self.inner.role.peer();
    apply_bootstrap(&mut self.inner, record, sender)
  }

  /// Apply a bootstrap record this peer is sending.
  pub fn record_send_bootstrap(
    &mut self,
    record: &BootstrapRecord,
  ) -> Result<SessionEffects, ProtocolError> {
    let sender = self.inner.role;
    apply_bootstrap(&mut self.inner, record, sender)
  }

  /// Apply a selected-version frame received from the peer.
  pub fn ingest_frame(
    &mut self,
    frame: &DecodedFrame<'_>,
  ) -> Result<SessionEffects, ProtocolError> {
    let sender = self.inner.role.peer();
    apply_frame(&mut self.inner, frame, sender)
  }

  /// Apply a selected-version frame this peer is sending.
  pub fn record_send_frame(
    &mut self,
    frame: &DecodedFrame<'_>,
  ) -> Result<SessionEffects, ProtocolError> {
    let sender = self.inner.role;
    apply_frame(&mut self.inner, frame, sender)
  }
}
