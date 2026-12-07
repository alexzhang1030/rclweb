//! A host-scoped one-way native observation topic, independent of web routes.

use super::RclBackend;
use super::embedded::{EmbeddedRosRuntime, SessionScope, wait_closed};
use crate::backend::{
  BackendError, ChannelSpec, EntityId, RosBackend, SAMPLE_HEADER_PREFIX, SubscriptionSample,
};
use crate::config::SUPPORT_ROW_J_FT;
use crate::qos::EffectiveQos;
use bytes::Bytes;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

mod compare;
pub use compare::ShadowDeliveryStats;

const PREFIX: &str = "/rclweb_shadow";
pub(super) const MAX_SAMPLE: usize = 64 * 1024;
const QUEUE_DEPTH: usize = 4;
const PEER_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const DISCOVERY_WINDOW: Duration = Duration::from_secs(5);
const SOURCE_QOS: EffectiveQos = EffectiveQos {
  reliable: false,
  transient_local: false,
  keep_all: false,
  depth: QUEUE_DEPTH as u32,
  manual_by_topic: false,
};
const TARGET_QOS: EffectiveQos = EffectiveQos { reliable: true, ..SOURCE_QOS };

/// An operator-provisioned exact source observation topic and its pinned Jazzy
/// interface. Typesupport is checked locally in both runtimes.
pub struct ShadowTopicSpec<'a> {
  pub source_topic: &'a str,
  pub type_name: &'a str,
  pub expected_rihs: &'a str,
}

/// One output branch, which may share a native subscription with another
/// branch. Stop explicitly and await [Self::detach] before reattaching; when
/// dropped, cleanup is asynchronous. Either runtime's shutdown also stops it.
#[must_use = "dropping the handle stops forwarding"]
pub struct ShadowTopic {
  target: String,
  close: watch::Sender<bool>,
  task: Option<JoinHandle<Result<(), BackendError>>>,
  comparison: Option<Arc<compare::DeliveryCounters>>,
}

impl ShadowTopic {
  pub fn target_topic(&self) -> &str {
    &self.target
  }

  /// Coverage of this branch in a comparison, not acknowledgment by ROS readers.
  /// A stopped or lossy branch must not be treated as a complete comparison.
  pub fn comparison_stats(&self) -> Option<ShadowDeliveryStats> {
    self.comparison.as_ref().map(|value| value.snapshot())
  }

  /// Wait for this branch's destination publication to be destroyed. A shared
  /// source subscription remains until both comparison branches stop. Samples already in
  /// flight or in a receiving reader's queue can still be observed.
  pub async fn detach(mut self) -> Result<(), BackendError> {
    self.close.send_replace(true);
    self
      .task
      .take()
      .expect("owned forwarding task")
      .await
      .map_err(|_| BackendError::new(13, "shadow topic task ended unexpectedly"))?
  }
}

impl Drop for ShadowTopic {
  fn drop(&mut self) {
    self.close.send_replace(true);
  }
}

#[derive(Clone)]
struct Side {
  backend: Weak<RclBackend>,
  scope: Arc<SessionScope>,
}

impl Side {
  fn from_runtime(runtime: &EmbeddedRosRuntime) -> Self {
    Self {
      backend: Arc::downgrade(runtime.backend.as_ref().expect("owned backend")),
      scope: Arc::clone(&runtime.scope),
    }
  }
}

impl EmbeddedRosRuntime {
  /// Start one one-way observation route between distinct native Jazzy/Fast
  /// DDS domains. Requires current matching native peers on both sides;
  /// returns an error rather than activating a partially connected route.
  ///
  /// This adds no web permissions. The destination is always the source name
  /// below `/rclweb_shadow`, and that namespace cannot be a bridge source.
  pub async fn attach_shadow_topic(
    &self,
    shadow: &Self,
    spec: ShadowTopicSpec<'_>,
  ) -> Result<ShadowTopic, BackendError> {
    if self.config.domain_id == shadow.config.domain_id {
      return Err(invalid("source and shadow require distinct DDS domains"));
    }
    if self.config.support_row != SUPPORT_ROW_J_FT || shadow.config.support_row != SUPPORT_ROW_J_FT
    {
      return Err(invalid("only the native Jazzy/Fast DDS support row is supported"));
    }
    let (source_spec, target_spec) = checked_specs(&spec)?;
    let target = target_spec.topic.clone();
    let source = Side::from_runtime(self);
    let shadow = Side::from_runtime(shadow);
    let _source_slot = source
      .scope
      .shadow_slot
      .clone()
      .try_acquire_owned()
      .map_err(|_| BackendError::new(13, "source runtime already has a shadow route"))?;
    let _shadow_slot = shadow
      .scope
      .shadow_slot
      .clone()
      .try_acquire_owned()
      .map_err(|_| BackendError::new(13, "target runtime already has a shadow route"))?;

    let (close, stop) = watch::channel(false);
    let (ready, result) = oneshot::channel();
    let rihs = spec.expected_rihs.to_owned();
    let task = tokio::spawn(async move {
      // Hold admission until both entity destructions and backend Arc drops
      // finish. The host's orderly shutdown waits on the corresponding write lock.
      let _slots = (_source_slot, _shadow_slot);
      let _source_idle = source.scope.sessions.read().await;
      let _shadow_idle = shadow.scope.sessions.read().await;
      let source_stop = source.scope.closing.subscribe();
      let shadow_stop = shadow.scope.closing.subscribe();
      let (Some(source_backend), Some(shadow_backend)) =
        (source.backend.upgrade(), shadow.backend.upgrade())
      else {
        let _ = ready.send(Err(closed()));
        return Ok(());
      };
      let backends = (&*source_backend, &*shadow_backend);
      let stop = async {
        tokio::select! {
          () = wait_closed(stop) => {},
          () = wait_closed(source_stop) => {},
          () = wait_closed(shadow_stop) => {},
        }
      };
      tokio::pin!(stop);
      let mut created = (None, None);
      let mut ready = Some(ready);
      let outcome = async {
        if stopped(stop.as_mut()).await { return Err(closed()); }
        let (source, shadow) = backends;
        source.verify_topic_rihs(&source_spec.type_name, &rihs).await?;
        shadow.verify_topic_rihs(&target_spec.type_name, &rihs).await?;
        let deadline = Instant::now() + DISCOVERY_WINDOW;
        loop {
          let (senders, _, _) = source.shadow_topic_counts(&source_spec.topic, None).await?;
          let (target_publishers, target_readers, _) = shadow.shadow_topic_counts(&target_spec.topic, None).await?;
          if target_publishers > 0 {
            return Err(invalid("destination already has a native publisher"));
          }
          check_type(shadow, &target_spec, false).await?;
          if senders > 0 && target_readers > 0 && check_type(source, &source_spec, true).await? { break; }
          if !wait_peer_tick(stop.as_mut(), deadline).await? { return Err(no_matches()); }
        }
        let (sink, mut samples) = mpsc::channel(QUEUE_DEPTH);
        // Do not cancel entity-creation futures: either they fail, or the
        // resulting id must be collected and destroyed even on shutdown.
        if stopped(stop.as_mut()).await { return Err(closed()); }
        let subscription = source.shadow_subscription(&source_spec, sink).await?;
        created.0 = Some(subscription);
        if stopped(stop.as_mut()).await { return Err(closed()); }
        let publisher = shadow.create_publisher(&target_spec).await?;
        created.1 = Some(publisher);
        loop {
          if compatible(backends, (&source_spec, &target_spec), (subscription, publisher)).await? { break; }
          if !wait_peer_tick(stop.as_mut(), deadline).await? { return Err(no_matches()); }
        }
        if stopped(stop.as_mut()).await { return Err(closed()); }
        if ready.take().expect("readiness sent once").send(Ok(())).is_err() {
          return Ok(()); // The caller cancelled attachment; no data is sent.
        }
        // Do not replay queued samples taken before activation.
        for _ in 0..QUEUE_DEPTH { if samples.try_recv().is_err() { break; } }
        let mut tick = tokio::time::interval(PEER_CHECK_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
          tokio::select! {
            biased;
            () = stop.as_mut() => return Ok(()),
            _ = tick.tick() => {
              if !compatible(backends, (&source_spec, &target_spec), (subscription, publisher)).await? {
                return Err(no_matches());
              }
            }
            sample = samples.recv() => {
              let Some(sample) = sample else { return Err(closed()); };
              if let Some(payload) = checked_cdr(sample) {
                // Finish any in-flight native publish before destroying entities.
                shadow.publish(publisher, payload).await?;
              }
            }
          }
        }
      }.await;
      if let Some(entity) = created.0 {
        backends.0.destroy(entity).await;
      }
      if let Some(entity) = created.1 {
        backends.1.destroy(entity).await;
      }
      if let Some(ready) = ready {
        let _ = ready.send(outcome);
        Ok(())
      } else {
        outcome
      }
    });
    let handle = ShadowTopic { target, close, task: Some(task), comparison: None };
    match result.await {
      Ok(Ok(())) => Ok(handle),
      Ok(Err(error)) => {
        // Return only after entity cleanup and permit release on failed attach.
        let _ = handle.detach().await;
        Err(error)
      }
      Err(_) => {
        let _ = handle.detach().await;
        Err(closed())
      }
    }
  }
}

fn checked_specs(spec: &ShadowTopicSpec<'_>) -> Result<(ChannelSpec, ChannelSpec), BackendError> {
  let target = target_topic(spec.source_topic)?;
  let type_segments: Vec<_> = spec.type_name.split('/').collect();
  if spec.type_name.len() > 160
    || type_segments.len() != 3
    || type_segments[1] != "msg"
    || !segment(type_segments[0])
    || !segment(type_segments[2])
    || !valid_rihs(spec.expected_rihs)
  {
    return Err(invalid("an exact ROS message type and nonzero lowercase RIHS01 are required"));
  }
  let source_spec = ChannelSpec {
    channel_id: 1,
    topic: spec.source_topic.to_owned(),
    type_name: spec.type_name.to_owned(),
    qos: SOURCE_QOS,
  };
  let target_spec = ChannelSpec { topic: target, qos: TARGET_QOS, ..source_spec.clone() };
  Ok((source_spec, target_spec))
}

fn segment(s: &str) -> bool {
  let mut bytes = s.bytes();
  bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
    && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn target_topic(source: &str) -> Result<String, BackendError> {
  let Some(parts) = source.strip_prefix('/') else {
    return Err(invalid("source topic must be absolute"));
  };
  if source.len() > 220
    || !parts.split('/').all(segment)
    || source == PREFIX
    || source.strip_prefix(PREFIX).is_some_and(|suffix| suffix.starts_with('/'))
  {
    return Err(invalid("invalid exact observation topic or reserved shadow namespace"));
  }
  Ok(format!("{PREFIX}{source}"))
}

fn valid_rihs(hash: &str) -> bool {
  hash.strip_prefix("RIHS01_").is_some_and(|s| {
    s.len() == 64
      && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
      && s.bytes().any(|b| b != b'0')
  })
}

fn invalid(message: &str) -> BackendError {
  BackendError::new(12, message)
}
fn closed() -> BackendError {
  BackendError::new(16, "shadow topic attachment closed")
}
fn no_matches() -> BackendError {
  BackendError::new(
    11,
    "shadow topic requires matching source publisher and destination readers with compatible QoS",
  )
}

async fn check_type(
  backend: &RclBackend,
  spec: &ChannelSpec,
  required: bool,
) -> Result<bool, BackendError> {
  match backend.graph_topics().await?.into_iter().find(|(name, _)| name == &spec.topic) {
    None => Ok(!required),
    Some((_, types)) if !types.is_empty() && types.iter().all(|name| name == &spec.type_name) => {
      Ok(true)
    }
    Some(_) => Err(BackendError::schema_unavailable(
      "shadow topic graph contains a conflicting ROS message type",
    )),
  }
}

async fn compatible(
  (source, shadow): (&RclBackend, &RclBackend),
  (source_spec, target_spec): (&ChannelSpec, &ChannelSpec),
  (subscription, publisher): (EntityId, EntityId),
) -> Result<bool, BackendError> {
  let (source_publishers, _, source_matches) =
    source.shadow_topic_counts(&source_spec.topic, Some((subscription, false))).await?;
  let (target_publishers, target_readers, target_matches) =
    shadow.shadow_topic_counts(&target_spec.topic, Some((publisher, true))).await?;
  if target_publishers > 1 {
    return Err(invalid("destination now has another native publisher"));
  }
  let source_exact = check_type(source, source_spec, true).await?;
  let target_exact = check_type(shadow, target_spec, true).await?;
  Ok(
    source_exact
      && target_exact
      && source_publishers > 0
      && source_matches == source_publishers
      && target_publishers == 1
      && target_readers > 0
      && target_matches == target_readers,
  )
}

async fn stopped(stop: std::pin::Pin<&mut impl Future<Output = ()>>) -> bool {
  tokio::select! { biased; () = stop => true, () = std::future::ready(()) => false }
}

async fn wait_peer_tick(
  stop: std::pin::Pin<&mut impl Future<Output = ()>>,
  deadline: Instant,
) -> Result<bool, BackendError> {
  if Instant::now() >= deadline {
    return Ok(false);
  }
  tokio::select! { biased; () = stop => Err(closed()), () = tokio::time::sleep(PEER_CHECK_INTERVAL) => Ok(true) }
}

fn checked_cdr(sample: SubscriptionSample) -> Option<Bytes> {
  let payload = sample.payload();
  if !(4..=MAX_SAMPLE).contains(&payload.len()) || !matches!(payload[..2], [0, 0 | 1]) {
    return None;
  }
  Some(Bytes::from(sample.frame_buf).slice(SAMPLE_HEADER_PREFIX..))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn exact_names_only_and_bridge_namespace_is_terminal() {
    assert_eq!(target_topic("/lab/observations").unwrap(), "/rclweb_shadow/lab/observations");
    for invalid in [
      "lab",
      "/",
      "/lab/**",
      "/lab//temp",
      "/lab/~temp",
      "/rclweb_shadow",
      "/rclweb_shadow/lab/temp",
    ] {
      assert!(target_topic(invalid).is_err(), "{invalid}");
    }
  }

  #[test]
  fn keep_only_bounded_plain_cdr1() {
    let sample = |data: &[u8]| SubscriptionSample::from_payload(1, data);
    assert!(checked_cdr(sample(&[0, 1, 0, 0, 4])).is_some());
    for data in [vec![], vec![0, 6, 0, 0], vec![0, 1, 0, 0][..3].to_vec(), vec![0; MAX_SAMPLE + 1]]
    {
      assert!(checked_cdr(sample(&data)).is_none());
    }
  }
}
