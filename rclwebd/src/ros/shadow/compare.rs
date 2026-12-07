//! Fixed A/B shadow fanout. Each destination owns its queue, publisher and task.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::OwnedSemaphorePermit;

/// Per-branch gateway observations. Counts cover the local fanout only, not
/// source DDS loss or consumption by downstream processors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowDeliveryStats {
  pub active: bool,
  pub published: u64,
  pub queue_drops: u64,
}

#[derive(Default)]
pub(super) struct DeliveryCounters {
  active: AtomicBool,
  published: AtomicU64,
  queue_drops: AtomicU64,
}

impl DeliveryCounters {
  pub(super) fn snapshot(&self) -> ShadowDeliveryStats {
    ShadowDeliveryStats {
      active: self.active.load(Ordering::Acquire),
      published: self.published.load(Ordering::Relaxed),
      queue_drops: self.queue_drops.load(Ordering::Relaxed),
    }
  }
}

struct Fanout {
  send: mpsc::Sender<Bytes>,
  counts: Arc<DeliveryCounters>,
}

impl Fanout {
  fn offer(&self, value: Bytes) {
    if matches!(self.send.try_send(value), Err(mpsc::error::TrySendError::Full(_))) {
      self.counts.queue_drops.fetch_add(1, Ordering::Relaxed);
    }
  }
}

async fn readiness(value: oneshot::Receiver<Result<(), BackendError>>) -> Result<(), BackendError> {
  value.await.map_err(|_| closed())?
}

fn lease(side: &Side) -> Result<OwnedSemaphorePermit, BackendError> {
  side
    .scope
    .shadow_slot
    .clone()
    .try_acquire_owned()
    .map_err(|_| BackendError::new(13, "runtime already has a shadow route"))
}

impl EmbeddedRosRuntime {
  /// Attach one checked source observation to two independently owned Jazzy /
  /// Fast DDS shadow domains. No data is forwarded until both outputs have
  /// matched; after that, stopping either branch does not stop the other.
  ///
  /// These handles copy input only. Compare actual downstream outputs by
  /// their application-level sequence/correlation, not arrival order.
  pub async fn attach_shadow_comparison(
    &self,
    a: &Self,
    b: &Self,
    spec: ShadowTopicSpec<'_>,
  ) -> Result<(ShadowTopic, ShadowTopic), BackendError> {
    if self.config.domain_id == a.config.domain_id
      || self.config.domain_id == b.config.domain_id
      || a.config.domain_id == b.config.domain_id
    {
      return Err(invalid("comparison requires three distinct DDS domains"));
    }
    if [self, a, b].iter().any(|side| side.config.support_row != SUPPORT_ROW_J_FT) {
      return Err(invalid("only the native Jazzy/Fast DDS support row is supported"));
    }
    let (src, dst) = checked_specs(&spec)?;
    let [source, target_a, target_b] = [self, a, b].map(Side::from_runtime);
    let [source_permit, a_permit, b_permit] =
      [lease(&source)?, lease(&target_a)?, lease(&target_b)?];
    let (activate, active) = watch::channel(false);
    let source_stop = source.scope.closing.subscribe();
    let (stop_branches, branch_health) = watch::channel(false);
    let (a, a_ready, a_queue) = branch(
      target_a,
      a_permit,
      dst.clone(),
      spec.expected_rihs.to_owned(),
      active.clone(),
      source_stop.clone(),
      branch_health.clone(),
    );
    let (b, b_ready, b_queue) = branch(
      target_b,
      b_permit,
      dst,
      spec.expected_rihs.to_owned(),
      active.clone(),
      source_stop.clone(),
      branch_health.clone(),
    );
    let (source_ready, ready) = oneshot::channel();
    let hash = spec.expected_rihs.to_owned();
    let source_task = tokio::spawn(async move {
      // Keep source shutdown gated until the source entity and both targets
      // are done. Only the router polls the source; targets own independent
      // native command queues and expose backpressure as drops, never awaits.
      let _permit = source_permit;
      let _idle = source.scope.sessions.read().await;
      let Some(backend) = source.backend.upgrade() else {
        let _ = source_ready.send(Err(closed()));
        return;
      };
      // All receivers close once either their local handle/runtime ends or
      // the source fails. Shutdown is also signalled via source scope.
      let mut entity = None;
      let mut ready = Some(source_ready);
      let end = async {
        let mut active = active;
        let stop = async {
          tokio::select! {
            () = wait_closed(source_stop) => {},
            () = async { tokio::join!(a_queue.send.closed(), b_queue.send.closed()); } => {},
          }
        };
        tokio::pin!(stop);
        backend.verify_topic_rihs(&src.type_name, &hash).await?;
        let (sink, mut samples) = mpsc::channel(QUEUE_DEPTH);
        let subscription = backend.shadow_subscription(&src, sink).await?;
        entity = Some(subscription);
        let deadline = Instant::now() + DISCOVERY_WINDOW;
        loop {
          if source_matches(&backend, &src, subscription).await? {
            break;
          }
          if !wait_peer_tick(stop.as_mut(), deadline).await? {
            return Err(no_matches());
          }
        }
        if ready.take().expect("source readiness sent once").send(Ok(())).is_err() {
          return Ok(());
        }
        tokio::select! {
          () = stop.as_mut() => return Ok(()),
          update = active.wait_for(|started| *started) => { if update.is_err() { return Ok(()); } }
        }
        for _ in 0..QUEUE_DEPTH {
          if samples.try_recv().is_err() {
            break;
          }
        }
        let mut tick = interval();
        loop {
          tokio::select! {
            biased;
            () = stop.as_mut() => return Ok(()),
            _ = tick.tick() => {
              if !source_matches(&backend, &src, subscription).await? { return Err(no_matches()); }
            }
            sample = samples.recv() => {
              let Some(sample) = sample else { return Err(closed()); };
              if let Some(payload) = checked_cdr(sample) {
                a_queue.offer(payload.clone());
                b_queue.offer(payload);
              }
            }
          }
        }
      }
      .await;
      stop_branches.send_replace(true);
      if let Some(entity) = entity {
        backend.destroy(entity).await;
      }
      if let Some(ready) = ready {
        let _ = ready.send(end);
      }
      // An owner shutdown waits for target entity cleanup, not just queue closure.
      tokio::join!(a_queue.send.closed(), b_queue.send.closed());
    });
    match tokio::try_join!(readiness(ready), readiness(a_ready), readiness(b_ready)) {
      Ok(_) => {
        activate.send_replace(true);
        Ok((a, b))
      }
      Err(error) => {
        drop(activate);
        let _ = tokio::join!(a.detach(), b.detach(), source_task);
        Err(error)
      }
    }
  }
}

fn interval() -> tokio::time::Interval {
  let mut tick = tokio::time::interval(PEER_CHECK_INTERVAL);
  tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
  tick
}

async fn source_matches(
  backend: &RclBackend,
  spec: &ChannelSpec,
  entity: EntityId,
) -> Result<bool, BackendError> {
  let (senders, _, matched) =
    backend.shadow_topic_counts(&spec.topic, Some((entity, false))).await?;
  Ok(check_type(backend, spec, true).await? && senders > 0 && senders == matched)
}

async fn target_matches(
  backend: &RclBackend,
  spec: &ChannelSpec,
  entity: EntityId,
) -> Result<bool, BackendError> {
  let (publishers, readers, matched) =
    backend.shadow_topic_counts(&spec.topic, Some((entity, true))).await?;
  if publishers > 1 {
    return Err(invalid("destination now has another native publisher"));
  }
  Ok(check_type(backend, spec, true).await? && publishers == 1 && readers > 0 && readers == matched)
}

fn branch(
  side: Side,
  permit: OwnedSemaphorePermit,
  spec: ChannelSpec,
  hash: String,
  mut active: watch::Receiver<bool>,
  source_stop: watch::Receiver<bool>,
  branch_health: watch::Receiver<bool>,
) -> (ShadowTopic, oneshot::Receiver<Result<(), BackendError>>, Fanout) {
  let (close, handle_stop) = watch::channel(false);
  let (ready, result) = oneshot::channel();
  let (send, mut samples) = mpsc::channel(QUEUE_DEPTH);
  let counts = Arc::new(DeliveryCounters::default());
  let branch_counts = Arc::clone(&counts);
  let target = spec.topic.clone();
  let task = tokio::spawn(async move {
    let _permit = permit;
    let _idle = side.scope.sessions.read().await;
    let stop = async {
      tokio::select! {
        () = wait_closed(handle_stop) => {},
        () = wait_closed(source_stop) => {},
        () = wait_closed(branch_health) => {},
        () = wait_closed(side.scope.closing.subscribe()) => {},
      }
    };
    tokio::pin!(stop);
    let Some(backend) = side.backend.upgrade() else {
      let _ = ready.send(Err(closed()));
      return Ok(());
    };
    let mut ready = Some(ready);
    let mut entity = None;
    let outcome = async {
      backend.verify_topic_rihs(&spec.type_name, &hash).await?;
      let deadline = Instant::now() + DISCOVERY_WINDOW;
      loop {
        let (publishers, readers, _) = backend.shadow_topic_counts(&spec.topic, None).await?;
        if publishers > 0 {
          return Err(invalid("destination already has a native publisher"));
        }
        check_type(&backend, &spec, false).await?;
        if readers > 0 {
          break;
        }
        if !wait_peer_tick(stop.as_mut(), deadline).await? {
          return Err(no_matches());
        }
      }
      if stopped(stop.as_mut()).await {
        return Err(closed());
      }
      let publisher = backend.create_publisher(&spec).await?;
      entity = Some(publisher);
      loop {
        if target_matches(&backend, &spec, publisher).await? {
          break;
        }
        if !wait_peer_tick(stop.as_mut(), deadline).await? {
          return Err(no_matches());
        }
      }
      if ready.take().expect("target readiness sent once").send(Ok(())).is_err() {
        return Ok(());
      }
      tokio::select! {
        () = stop.as_mut() => return Ok(()),
        update = active.wait_for(|started| *started) => { if update.is_err() { return Ok(()); } }
      }
      branch_counts.active.store(true, Ordering::Release);
      let mut tick = interval();
      loop {
        tokio::select! {
          biased;
          () = stop.as_mut() => return Ok(()),
          _ = tick.tick() => {
            if !target_matches(&backend, &spec, publisher).await? { return Err(no_matches()); }
          }
          sample = samples.recv() => {
            if let Some(value) = sample {
              backend.publish(publisher, value).await?;
              branch_counts.published.fetch_add(1, Ordering::Relaxed);
            } else {
              return Ok(());
            }
          }
        }
      }
    }
    .await;
    branch_counts.active.store(false, Ordering::Release);
    if let Some(entity) = entity {
      backend.destroy(entity).await;
    }
    drop(samples);
    if let Some(ready) = ready {
      let _ = ready.send(outcome);
      Ok(())
    } else {
      outcome
    }
  });
  (
    ShadowTopic { target, close, task: Some(task), comparison: Some(Arc::clone(&counts)) },
    result,
    Fanout { send, counts },
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn full_branch_does_not_wait_or_drop_its_healthy_sibling() {
    let (slow, _blocked) = mpsc::channel(1);
    let (healthy, mut receiving) = mpsc::channel(1);
    let slow = Fanout { send: slow, counts: Arc::default() };
    let healthy = Fanout { send: healthy, counts: Arc::default() };
    slow.offer(Bytes::from_static(b"stuck"));
    for _ in 0..8 {
      slow.offer(Bytes::from_static(b"input"));
      healthy.offer(Bytes::from_static(b"input"));
      assert_eq!(receiving.try_recv().unwrap(), "input");
    }
    assert_eq!(slow.counts.snapshot().queue_drops, 8);
    assert_eq!(healthy.counts.snapshot().queue_drops, 0);
  }
}
