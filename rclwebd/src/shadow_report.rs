//! Read-only coverage report for an explicitly tracked A/B observation window.
//! It does not start ROS entities, attach routes, or publish control outcomes.

use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, btree_map::Entry};
use std::io::{self, Write};

/// Inputs must be explicitly observed and unique; no contiguous IDs are inferred.
pub const MAX_SHADOW_REPORT_INPUTS: usize = 128;
/// Maximum compact JSON bytes retained for a single downstream result.
pub const MAX_SHADOW_REPORT_OUTPUT_BYTES: usize = 4 * 1024;
const MAX_JSON_DEPTH: usize = 16;

/// The isolated downstream processor that emitted a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowSide {
  A,
  B,
}

/// How the operator finished collecting this side for the window. Timeouts
/// and truncation are explicit inputs, not inferred from transport counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureEnd {
  Complete,
  Timeout,
  Truncated,
}

/// How this side was collected and its independent observed queue-drop count.
/// Drops are coverage diagnostics; they cannot be assigned to a sequence here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ShadowCapture {
  pub end: CaptureEnd,
  pub queue_drops: u64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum ShadowOutput {
  Output(Value),
  Missing,
  TimedOut,
  Truncated,
  Conflict,
}

impl ShadowOutput {
  fn unobserved(end: CaptureEnd) -> Self {
    match end {
      CaptureEnd::Complete => Self::Missing,
      CaptureEnd::Timeout => Self::TimedOut,
      CaptureEnd::Truncated => Self::Truncated,
    }
  }
}

/// Structural JSON equality for two actual outputs, never an automatic
/// pass/fail decision or a tolerance calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowOutcome {
  Different,
  Unchanged,
  NotCompared,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ShadowReportRow {
  /// Decimal string preserves exact u64 IDs for JSON/JavaScript consumers.
  pub sequence: String,
  pub outcome: ShadowOutcome,
  pub a: ShadowOutput,
  pub b: ShadowOutput,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ShadowReportTotals {
  pub different: usize,
  pub unchanged: usize,
  pub not_compared: usize,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ShadowComparisonReport {
  pub version: u8,
  pub a: ShadowCapture,
  pub b: ShadowCapture,
  pub totals: ShadowReportTotals,
  pub rows: Vec<ShadowReportRow>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ShadowReportError {
  EmptyWindow,
  WindowTooLarge,
  DuplicateSequence(u64),
  UnknownSequence(u64),
}

impl std::fmt::Display for ShadowReportError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::EmptyWindow => f.write_str("shadow report window requires at least one observed input"),
      Self::WindowTooLarge => {
        write!(f, "shadow report window accepts at most {MAX_SHADOW_REPORT_INPUTS} inputs")
      }
      Self::DuplicateSequence(sequence) => {
        write!(f, "shadow report window received duplicate input sequence {sequence}")
      }
      Self::UnknownSequence(sequence) => {
        write!(f, "shadow output sequence {sequence} was not observed in this window")
      }
    }
  }
}

impl std::error::Error for ShadowReportError {}

#[derive(Default)]
struct Observed {
  a: Option<ShadowOutput>,
  b: Option<ShadowOutput>,
}

/// A bounded accumulator. Capture downstream A/B outputs from the existing
/// isolated readers; discard the window or finish it explicitly at deadline.
///
/// Repeated structurally identical results are idempotent. A conflicting
/// duplicate or an oversized/deep output cannot be silently selected as the
/// actual result; its row remains explicitly incomplete.
pub struct ShadowReportWindow {
  items: BTreeMap<u64, Observed>,
}

impl ShadowReportWindow {
  pub fn new(expected: impl IntoIterator<Item = u64>) -> Result<Self, ShadowReportError> {
    let mut items = BTreeMap::new();
    for sequence in expected {
      if items.len() == MAX_SHADOW_REPORT_INPUTS {
        return Err(ShadowReportError::WindowTooLarge);
      }
      match items.entry(sequence) {
        Entry::Vacant(slot) => {
          slot.insert(Observed::default());
        }
        Entry::Occupied(_) => return Err(ShadowReportError::DuplicateSequence(sequence)),
      }
    }
    if items.is_empty() {
      return Err(ShadowReportError::EmptyWindow);
    }
    Ok(Self { items })
  }

  pub fn record(
    &mut self,
    side: ShadowSide,
    sequence: u64,
    value: &Value,
  ) -> Result<(), ShadowReportError> {
    let item = self.items.get_mut(&sequence).ok_or(ShadowReportError::UnknownSequence(sequence))?;
    let slot = match side {
      ShadowSide::A => &mut item.a,
      ShadowSide::B => &mut item.b,
    };
    if matches!(slot, Some(ShadowOutput::Conflict | ShadowOutput::Truncated)) {
      return Ok(());
    }
    if !within_budget(value) {
      *slot = Some(ShadowOutput::Truncated);
    } else if let Some(ShadowOutput::Output(current)) = slot {
      if *current != *value {
        *slot = Some(ShadowOutput::Conflict);
      }
    } else {
      *slot = Some(ShadowOutput::Output(ordered_clone(value)));
    }
    Ok(())
  }

  pub fn finish(self, a: ShadowCapture, b: ShadowCapture) -> ShadowComparisonReport {
    let mut totals = ShadowReportTotals::default();
    let rows = self
      .items
      .into_iter()
      .map(|(sequence, observed)| {
        let left = observed.a.unwrap_or_else(|| ShadowOutput::unobserved(a.end));
        let right = observed.b.unwrap_or_else(|| ShadowOutput::unobserved(b.end));
        let outcome = match (&left, &right) {
          (ShadowOutput::Output(left), ShadowOutput::Output(right)) if left == right => {
            totals.unchanged += 1;
            ShadowOutcome::Unchanged
          }
          (ShadowOutput::Output(_), ShadowOutput::Output(_)) => {
            totals.different += 1;
            ShadowOutcome::Different
          }
          _ => {
            totals.not_compared += 1;
            ShadowOutcome::NotCompared
          }
        };
        ShadowReportRow { sequence: sequence.to_string(), outcome, a: left, b: right }
      })
      .collect();
    ShadowComparisonReport { version: 1, a, b, totals, rows }
  }
}

// Prune depth/width/large strings before serialization. Cap evaluation too,
// rather than scanning a huge externally assembled Value to count its bytes.
fn within_budget(value: &Value) -> bool {
  fn visit(value: &Value, depth: usize, left: &mut usize) -> Option<()> {
    if depth > MAX_JSON_DEPTH {
      return None;
    }
    *left = left.checked_sub(1)?;
    match value {
      Value::Array(items) => {
        for item in items {
          visit(item, depth + 1, left)?;
        }
      }
      Value::Object(items) => {
        for (key, item) in items {
          *left = left.checked_sub(key.len())?;
          visit(item, depth + 1, left)?;
        }
      }
      Value::String(value) => {
        *left = left.checked_sub(value.len())?;
      }
      _ => {}
    }
    Some(())
  }

  struct Budget(usize);
  impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
      self.0 = self.0.checked_sub(bytes.len()).ok_or(io::ErrorKind::WriteZero)?;
      Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
      Ok(())
    }
  }

  let mut left = MAX_SHADOW_REPORT_OUTPUT_BYTES;
  visit(value, 0, &mut left).is_some()
    && serde_json::to_writer(Budget(MAX_SHADOW_REPORT_OUTPUT_BYTES), value).is_ok()
}

fn ordered_clone(value: &Value) -> Value {
  match value {
    Value::Array(values) => Value::Array(values.iter().map(ordered_clone).collect()),
    Value::Object(values) => {
      let ordered = values.iter().collect::<BTreeMap<_, _>>();
      Value::Object(
        ordered.into_iter().map(|(k, v)| (k.clone(), ordered_clone(v))).collect::<Map<_, _>>(),
      )
    }
    value => value.clone(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn capture(end: CaptureEnd) -> ShadowCapture {
    ShadowCapture { end, queue_drops: 0 }
  }

  #[test]
  fn sequences_sort_numerically_and_only_observed_pairs_are_compared() {
    let mut window = ShadowReportWindow::new([u64::MAX, 22, 3, 5]).unwrap();
    window.record(ShadowSide::A, 22, &json!({"y":2, "x":1})).unwrap();
    window.record(ShadowSide::B, 22, &json!({"x":1, "y":2})).unwrap();
    window.record(ShadowSide::A, 3, &json!([2, 1])).unwrap();
    window.record(ShadowSide::B, 3, &json!([1, 2])).unwrap();
    window.record(ShadowSide::A, 5, &Value::Null).unwrap();
    let report = serde_json::to_value(window.finish(
      ShadowCapture { end: CaptureEnd::Timeout, queue_drops: 3 },
      capture(CaptureEnd::Complete),
    ))
    .unwrap();
    assert_eq!(report["a"]["queue_drops"], 3);
    assert_eq!(report["totals"], json!({"different":1,"unchanged":1,"not_compared":2}));
    assert_eq!(
      report["rows"],
      json!([
        {"sequence":"3","outcome":"different","a":{"state":"output","value":[2,1]},"b":{"state":"output","value":[1,2]}},
        {"sequence":"5","outcome":"not_compared","a":{"state":"output","value":null},"b":{"state":"missing"}},
        {"sequence":"22","outcome":"unchanged","a":{"state":"output","value":{"x":1,"y":2}},"b":{"state":"output","value":{"x":1,"y":2}}},
        {"sequence":"18446744073709551615","outcome":"not_compared","a":{"state":"timed_out"},"b":{"state":"missing"}}
      ])
    );
  }

  #[test]
  fn oversized_deep_conflicting_and_truncated_results_never_pair() {
    let mut window = ShadowReportWindow::new([1, 2, 3, 4]).unwrap();
    for sequence in 1..=4 {
      window.record(ShadowSide::A, sequence, &json!("valid")).unwrap();
    }
    window.record(ShadowSide::B, 1, &json!("valid")).unwrap();
    window.record(ShadowSide::B, 1, &json!("valid")).unwrap();
    window.record(ShadowSide::B, 1, &json!("different")).unwrap();
    window.record(ShadowSide::B, 1, &json!("valid")).unwrap();
    window.record(ShadowSide::B, 2, &json!("\n".repeat(2100))).unwrap();
    let nested = (0..20).fold(Value::Null, |child, _| json!([child]));
    window.record(ShadowSide::B, 3, &nested).unwrap();
    let report = window.finish(capture(CaptureEnd::Complete), capture(CaptureEnd::Truncated));
    assert_eq!(report.totals.not_compared, 4);
    assert_eq!(report.rows[0].b, ShadowOutput::Conflict);
    assert!(report.rows[1..].iter().all(|row| row.b == ShadowOutput::Truncated));
  }

  #[test]
  fn only_bounded_unique_observed_inputs_can_enter_window() {
    assert!(matches!(ShadowReportWindow::new([]), Err(ShadowReportError::EmptyWindow)));
    assert!(matches!(
      ShadowReportWindow::new([1, 1]),
      Err(ShadowReportError::DuplicateSequence(1))
    ));
    assert!(matches!(ShadowReportWindow::new(0..u64::MAX), Err(ShadowReportError::WindowTooLarge)));
    let mut window = ShadowReportWindow::new([1]).unwrap();
    assert_eq!(
      window.record(ShadowSide::A, 2, &Value::Null),
      Err(ShadowReportError::UnknownSequence(2))
    );
  }
}
