//! Bounded replay history for one reliable, transient-local subscription.
//!
//! The gateway feeds this history after assigning a sequence to a sample,
//! including while detached. An evicted prefix is distinguishable from an
//! actual producer loss. Both must be reported instead of silently skipping.

use std::collections::VecDeque;

/// Failure to prove contiguous data after a claimed cursor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayError {
  /// The sender never offered the claimed sequence.
  CursorAhead,
  /// The client needs data that was evicted or explicitly lost.
  Gap,
  /// No more sequence values can be assigned.
  SequenceExhausted,
}

/// Reliable sample history with owned frame data and both byte/count limits.
///
/// This type does not authenticate a session or track a detach deadline.
/// Its owner must check those independently before constructing a replay.
#[derive(Debug)]
pub struct ReplayHistory<T> {
  frames: VecDeque<(T, usize)>,
  bytes: usize,
  max_frames: usize,
  max_bytes: usize,
  next: u64,
  earliest: u64,
  lost: bool,
}

impl<T> ReplayHistory<T> {
  /// Cap the memory of samples retained for a single eligible channel.
  #[must_use]
  pub fn new(max_frames: usize, max_bytes: usize) -> Self {
    Self {
      frames: VecDeque::new(),
      bytes: 0,
      max_frames,
      max_bytes,
      next: 0,
      earliest: 0,
      lost: false,
    }
  }

  /// The next sender sequence on this channel, never implicitly wraps.
  #[must_use]
  pub const fn next_sequence(&self) -> u64 {
    self.next
  }

  /// Preserve the most recent contiguous suffix under both limits.
  ///
  /// `cost` must account for the full retained owned buffer, not just the
  /// encoded ROS payload. A sample larger than the limit is not retained.
  /// Returns the sequence just assigned. The owner can still send that
  /// sample live; clients missing it cannot resume until they acknowledge it.
  pub fn push(&mut self, value: T, cost: usize) -> Result<u64, ReplayError> {
    let seq = self.next;
    let next = seq.checked_add(1).ok_or(ReplayError::SequenceExhausted)?;
    self.next = next;
    if cost > self.max_bytes || self.max_frames == 0 {
      self.frames.clear();
      self.bytes = 0;
      self.earliest = next;
      return Ok(seq);
    }
    while self.frames.len() >= self.max_frames || self.bytes > self.max_bytes - cost {
      let (_, used) = self.frames.pop_front().expect("bounds require an existing frame");
      self.bytes -= used;
      self.earliest += 1;
    }
    self.frames.push_back((value, cost));
    self.bytes += cost;
    Ok(seq)
  }

  /// Mark a producer-side loss that happened before sequence assignment.
  ///
  /// No cursor proves coverage across this loss; only a newly opened channel
  /// can establish a clean baseline. This is different from bounded eviction.
  pub fn mark_producer_gap(&mut self) {
    self.lost = true;
    self.frames.clear();
    self.bytes = 0;
    self.earliest = self.next;
  }

  /// Resume strictly after the highest contiguous sequence accepted by the
  /// client. None means that the client has never accepted any frame.
  pub fn after(&self, cursor: Option<u64>) -> Result<impl Iterator<Item = &T>, ReplayError> {
    let first = match cursor {
      Some(seq) if seq < self.next => seq + 1,
      Some(_) => return Err(ReplayError::CursorAhead),
      None => 0,
    };
    if self.lost || first < self.earliest {
      return Err(ReplayError::Gap);
    }
    // The difference is bounded by the queue length because the queue stores
    // precisely the contiguous suffix [earliest, next).
    let skip = usize::try_from(first - self.earliest).expect("in-memory suffix length");
    Ok(self.frames.iter().skip(skip).map(|(value, _)| value))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn after(history: &ReplayHistory<u8>, cursor: Option<u64>) -> Result<Vec<u8>, ReplayError> {
    history.after(cursor).map(|iter| iter.copied().collect())
  }

  #[test]
  fn acknowledgements_omit_delivered_prefix_and_keep_wire_order() {
    let mut history = ReplayHistory::new(5, 16);
    assert_eq!(after(&history, None), Ok(vec![]));
    assert_eq!(after(&history, Some(0)), Err(ReplayError::CursorAhead));
    for n in 0..3 {
      assert_eq!(history.push(n, 2), Ok(u64::from(n)));
    }
    assert_eq!(history.next_sequence(), 3);
    assert_eq!(after(&history, None), Ok(vec![0, 1, 2]));
    assert_eq!(after(&history, Some(0)), Ok(vec![1, 2]));
    assert_eq!(after(&history, Some(2)), Ok(vec![]));
    assert_eq!(after(&history, Some(u64::MAX)), Err(ReplayError::CursorAhead));
  }

  #[test]
  fn byte_and_count_evictions_cannot_look_like_success() {
    let mut history = ReplayHistory::new(2, 4);
    history.push(0, 1).unwrap();
    history.push(1, 2).unwrap();
    history.push(2, 2).unwrap();
    assert_eq!(after(&history, None), Err(ReplayError::Gap));
    assert_eq!(after(&history, Some(0)), Ok(vec![1, 2]));
    history.push(3, 3).unwrap();
    assert_eq!(after(&history, Some(1)), Err(ReplayError::Gap));
    assert_eq!(after(&history, Some(2)), Ok(vec![3]));
    history.push(4, 5).unwrap();
    assert_eq!(after(&history, Some(3)), Err(ReplayError::Gap));
    assert_eq!(after(&history, Some(4)), Ok(vec![]));
    history.push(5, 0).unwrap();
    history.push(6, 0).unwrap();
    history.push(7, 0).unwrap();
    assert_eq!(after(&history, Some(4)), Err(ReplayError::Gap));
    assert_eq!(after(&history, Some(5)), Ok(vec![6, 7]));
  }

  #[test]
  fn producer_loss_is_not_overridden_by_a_later_cursor() {
    let mut history = ReplayHistory::new(8, 32);
    history.push(0, 1).unwrap();
    history.mark_producer_gap();
    history.push(2, 1).unwrap();
    assert_eq!(after(&history, Some(1)), Err(ReplayError::Gap));
  }

  #[test]
  fn sequence_never_wraps() {
    let mut history = ReplayHistory::new(1, 1);
    history.earliest = u64::MAX - 1;
    history.next = u64::MAX - 1;
    assert_eq!(history.push(3, 1), Ok(u64::MAX - 1));
    assert_eq!(history.push(4, 1), Err(ReplayError::SequenceExhausted));
    assert_eq!(history.next_sequence(), u64::MAX);
    assert_eq!(after(&history, Some(u64::MAX - 1)), Ok(vec![]));
  }
}
