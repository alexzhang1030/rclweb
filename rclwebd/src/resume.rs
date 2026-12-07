//! Single-owner, same-process handoff for an authenticated receiver.

use crate::backend::SubscriptionSample;
use crate::config::{GatewayConfig, SUPPORT_ROW_J_FT};
use crate::connection::ChannelRuntime;
use rclweb::{CborValue, EffectiveLimits, ServerHello, Session};
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::{
  sync::{mpsc, oneshot},
  time::Instant,
};

pub(crate) const CAPABILITY: u16 = 1;
pub(crate) const RETAINED_BYTES: usize = 256 * 1024;
pub(crate) const RETAINED_FRAMES: usize = 32;
const DETACHED_LIMIT: usize = 16;
pub(crate) const GRACE: Duration = Duration::from_secs(15);
pub(crate) type ResumeId = [u8; 32];

/// Immutable runtime/profile state checked before removing a detached entry.
/// The registry instance itself is the runtime/owner generation and is not
/// shared across routers backed by different ROS owners.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Binding {
  subject: String,
  gateway_instance: String,
  support_row: &'static str,
  domain_id: u8,
  policy_revision: String,
  wire_version: u8,
  capabilities: CborValue<'static>,
  limits: EffectiveLimits,
  graph_generation: u64,
}

impl Binding {
  pub(crate) fn new(
    config: &GatewayConfig,
    subject: &str,
    hello: &ServerHello,
    graph: u64,
  ) -> Self {
    Self {
      subject: subject.to_owned(),
      gateway_instance: config.gateway_instance_id.clone(),
      support_row: config.support_row.id,
      domain_id: config.domain_id,
      policy_revision: config.policy_revision.clone(),
      wire_version: hello.selected_wire_version,
      capabilities: crate::control::negotiated_capabilities_value(hello),
      limits: hello.effective_limits.clone(),
      graph_generation: graph,
    }
  }

  pub(crate) fn matches_wire(
    &self,
    fields: &std::collections::BTreeMap<u64, CborValue<'_>>,
  ) -> bool {
    let text = |key| match fields.get(&key) {
      Some(CborValue::Text(v)) => Some(v.as_ref()),
      _ => None,
    };
    text(7) == Some(self.gateway_instance.as_str())
      && text(8) == Some(self.support_row)
      && text(13) == Some(self.policy_revision.as_str())
      && fields.get(&6) == Some(&CborValue::Unsigned(0))
      && fields.get(&14) == Some(&CborValue::Unsigned(self.graph_generation))
      && fields.get(&43) == Some(&CborValue::Unsigned(u64::from(self.wire_version)))
      && fields.get(&44) == Some(&self.capabilities)
  }
}

pub(crate) struct Snapshot {
  pub(crate) prior_session: Session,
  pub(crate) channel_id: u32,
  pub(crate) channel: ChannelRuntime,
  pub(crate) samples: mpsc::Receiver<SubscriptionSample>,
  pub(crate) sample_sender: mpsc::Sender<SubscriptionSample>,
}

pub(crate) struct Claim {
  pub(crate) ack: Option<(u32, u64)>,
  pub(crate) answer: oneshot::Sender<Result<Snapshot, &'static str>>,
}

struct Slot {
  generation: u64,
  binding: Binding,
  deadline: Instant,
  claimant: oneshot::Sender<Claim>,
}

#[derive(Default)]
struct Store {
  generation: u64,
  detached: HashMap<ResumeId, Slot>,
}

#[derive(Default)]
pub(crate) struct ResumeRegistry(Mutex<Store>);

impl ResumeRegistry {
  pub(crate) fn permits(config: &GatewayConfig) -> bool {
    config.auth_mode == crate::auth::AuthMode::Oidc
      && config.oidc.is_some()
      && config.offer_subscription_resume
      && config.support_row == SUPPORT_ROW_J_FT
  }

  pub(crate) fn detach(
    &self,
    id: ResumeId,
    binding: Binding,
    deadline: Instant,
  ) -> Option<(u64, oneshot::Receiver<Claim>)> {
    let mut store = self.0.lock().ok()?;
    if store.detached.len() >= DETACHED_LIMIT || store.detached.contains_key(&id) {
      return None;
    }
    store.generation = store.generation.checked_add(1)?;
    let generation = store.generation;
    let (claimant, pending) = oneshot::channel();
    store.detached.insert(id, Slot { generation, binding, deadline, claimant });
    Some((generation, pending))
  }

  pub(crate) fn remove(&self, id: &ResumeId, generation: u64) {
    if let Ok(mut store) = self.0.lock()
      && store.detached.get(id).is_some_and(|slot| slot.generation == generation)
    {
      store.detached.remove(id);
    }
  }

  pub(crate) async fn claim(
    &self,
    id: &ResumeId,
    binding: &Binding,
    ack: Option<(u32, u64)>,
  ) -> Result<Snapshot, &'static str> {
    let Some((slot, answer)) = self.0.lock().ok().and_then(|mut store| {
      let slot = store.detached.get(id)?;
      if slot.binding != *binding || Instant::now() >= slot.deadline {
        return None;
      }
      let slot = store.detached.remove(id)?;
      let (answer, response) = oneshot::channel();
      slot.claimant.send(Claim { ack, answer }).ok()?;
      Some((slot.deadline, response))
    }) else {
      return Err("resume_unavailable");
    };
    answer.await.unwrap_or_else(|_| {
      Err(if Instant::now() >= slot { "resume_expired" } else { "resume_unavailable" })
    })
  }
}
