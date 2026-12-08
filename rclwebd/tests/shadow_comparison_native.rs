#![cfg(feature = "ros")]

use rclwebd::{
  GatewayConfig, SUPPORT_ROW_J_FT,
  ros::{EmbeddedRosRuntime, ShadowTopicSpec},
  shadow_report::{CaptureEnd, ShadowCapture, ShadowReportWindow, ShadowSide},
};
use serde_json::json;
use std::{
  collections::BTreeMap,
  error::Error,
  fs::{self, File},
  io,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  time::Duration,
};
use tokio::time::{sleep, timeout};

const SENSOR: &str = "/rclweb_comparison/sensor";
const SHADOW_SENSOR: &str = "/rclweb_shadow/rclweb_comparison/sensor";
const STRING: &str = "std_msgs/msg/String";
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

struct Fixture {
  dir: PathBuf,
  peers: Vec<Child>,
}

impl Fixture {
  fn start(source: u8, a: u8, b: u8) -> Result<Self> {
    let dir = std::env::temp_dir().join(format!("rclweb-shadow-comparison-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let mut fixture = Self { dir, peers: Vec::new() };
    fixture.phase("idle")?;
    let python = std::env::var_os("RCLWEB_SHADOW_COMPARISON_PYTHON").ok_or_else(|| {
      io::Error::other("run bash examples/shadow-comparison/run.sh to configure the native peer")
    })?;
    let script =
      Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/shadow-comparison/native_peer.py");
    for (role, domain) in [
      ("source", source),
      ("processor-a", a),
      ("processor-b", b),
      ("observer-a", a),
      ("observer-b", b),
    ] {
      let output = File::create(fixture.dir.join(role))?;
      fixture.peers.push(
        Command::new(&python)
          .arg(&script)
          .arg(role)
          .arg(domain.to_string())
          .arg(fixture.dir.join("phase"))
          .stdout(Stdio::from(output.try_clone()?))
          .stderr(Stdio::from(output))
          .spawn()?,
      );
    }
    Ok(fixture)
  }

  fn phase(&self, name: &str) -> Result<()> {
    let temp = self.dir.join("phase.tmp");
    fs::write(&temp, name)?;
    fs::rename(temp, self.dir.join("phase"))?;
    Ok(())
  }

  fn output(&self, role: &str) -> String {
    fs::read_to_string(self.dir.join(role)).unwrap_or_default()
  }

  async fn wait_for(&self, role: &str, prefix: &str) -> Result<String> {
    let value = timeout(Duration::from_secs(10), async {
      loop {
        if let Some(line) = self.output(role).lines().find_map(|line| line.strip_prefix(prefix)) {
          return line.to_owned();
        }
        sleep(Duration::from_millis(25)).await;
      }
    })
    .await
    .map_err(|_| {
      io::Error::other(format!("missing {prefix:?} from {role}: {}", self.output(role)))
    })?;
    Ok(value)
  }

  fn samples(&self, role: &str, label: &str, phase: &str) -> BTreeMap<u64, u64> {
    let prefix = format!("{label} {phase}:");
    self
      .output(role)
      .lines()
      .filter_map(|line| line.strip_prefix(&prefix)?.split_once(':'))
      .filter_map(|(sequence, value)| Some((sequence.parse().ok()?, value.parse().ok()?)))
      .collect()
  }

  async fn compare(&self, phase: &str) -> Result<()> {
    timeout(Duration::from_secs(10), async {
      loop {
        let source = self.samples("source", "source", phase);
        let a = self.samples("observer-a", "result", phase);
        let b = self.samples("observer-b", "result", phase);
        let matched = source
          .iter()
          .filter(|(seq, value)| {
            if let (Some(a), Some(b)) = (a.get(*seq), b.get(*seq)) {
              assert_eq!(*a, **value + 1);
              assert_eq!(*b, **value * 2);
              true
            } else {
              false
            }
          })
          .count();
        if matched >= 3 {
          break;
        }
        sleep(Duration::from_millis(30)).await;
      }
    })
    .await
    .map_err(|_| {
      io::Error::other(format!(
        "could not match three native results in {phase}: source={:?}; A={:?}; B={:?}",
        self.samples("source", "source", phase),
        self.samples("observer-a", "result", phase),
        self.samples("observer-b", "result", phase)
      ))
    })?;
    Ok(())
  }

  async fn verify_only_b(&self, phase: &str) -> Result<()> {
    self.phase(phase)?;
    timeout(Duration::from_secs(10), async {
      loop {
        let source = self.samples("source", "source", phase);
        let b = self.samples("observer-b", "result", phase);
        let n = b
          .iter()
          .filter(|(sequence, val)| source.get(*sequence).is_some_and(|input| **val == input * 2))
          .count();
        if n >= 8 {
          break;
        }
        sleep(Duration::from_millis(30)).await;
      }
    })
    .await
    .map_err(|_| io::Error::other("B or the original source stopped after A detached"))?;
    assert!(self.samples("observer-a", "result", phase).is_empty(), "A continued after detach");
    Ok(())
  }

  fn verify_paired_report(&self, phase: &str) -> Result<()> {
    let source = self.samples("source", "source", phase);
    let a = self.samples("observer-a", "result", phase);
    let b = self.samples("observer-b", "result", phase);
    let pairs: Vec<_> = source
      .keys()
      .filter_map(|sequence| Some((*sequence, *a.get(sequence)?, *b.get(sequence)?)))
      .take(3)
      .collect();
    assert_eq!(pairs.len(), 3);
    let sequences: Vec<_> = pairs.iter().map(|(sequence, _, _)| *sequence).collect();
    let mut window = ShadowReportWindow::new(sequences.iter().copied())?;
    for (sequence, a, b) in &pairs {
      window.record(ShadowSide::A, *sequence, &json!(a))?;
      window.record(ShadowSide::B, *sequence, &json!(b))?;
    }
    let report = serde_json::to_value(window.finish(
      ShadowCapture { end: CaptureEnd::Complete, queue_drops: 0 },
      ShadowCapture { end: CaptureEnd::Complete, queue_drops: 0 },
    ))?;
    let rows = report["rows"].as_array().expect("paired report rows");
    assert_eq!(rows.len(), pairs.len());
    for (row, (sequence, a, b)) in rows.iter().zip(pairs) {
      assert_eq!(row["sequence"], json!(sequence.to_string()));
      assert_eq!(row["outcome"], "different");
      assert_eq!(row["a"]["state"], "output");
      assert_eq!(row["b"]["state"], "output");
      assert_eq!(row["a"]["value"], a);
      assert_eq!(row["b"]["value"], b);
    }
    Ok(())
  }

  fn verify_one_sided_report(&self, phase: &str, observed_side: ShadowSide) -> Result<()> {
    let source = self.samples("source", "source", phase);
    let a = self.samples("observer-a", "result", phase);
    let b = self.samples("observer-b", "result", phase);
    let (seen, missing, seen_key, missing_key) = match observed_side {
      ShadowSide::A => (&a, &b, "a", "b"),
      ShadowSide::B => (&b, &a, "b", "a"),
    };
    assert!(missing.is_empty(), "{missing_key} unexpectedly emitted in {phase}");
    let omissions = self.output("processor-b");
    let observed: Vec<_> = source
      .keys()
      .filter(|sequence| {
        phase != "b-omitted" || omissions.lines().any(|line| line == format!("omitted {sequence}"))
      })
      .filter_map(|sequence| Some((*sequence, *seen.get(sequence)?)))
      .take(2)
      .collect();
    assert_eq!(observed.len(), 2);
    let mut window = ShadowReportWindow::new(observed.iter().map(|(sequence, _)| *sequence))?;
    for (sequence, value) in &observed {
      window.record(observed_side, *sequence, &json!(value))?;
    }
    let complete = ShadowCapture { end: CaptureEnd::Complete, queue_drops: 0 };
    let timed_out = ShadowCapture { end: CaptureEnd::Timeout, queue_drops: 0 };
    let (capture_a, capture_b) = match observed_side {
      ShadowSide::A => (complete, timed_out),
      ShadowSide::B => (timed_out, complete),
    };
    let report = serde_json::to_value(window.finish(capture_a, capture_b))?;
    let rows = report["rows"].as_array().expect("one-sided report rows");
    assert_eq!(rows.len(), observed.len());
    for (row, (sequence, value)) in rows.iter().zip(observed) {
      assert_eq!(row["sequence"], json!(sequence.to_string()));
      assert_eq!(row["outcome"], "not_compared");
      assert_eq!(row[missing_key]["state"], "timed_out");
      assert!(row[missing_key].get("value").is_none(), "missing side rendered a value: {row}");
      assert_eq!(row[seen_key]["state"], "output");
      assert_eq!(row[seen_key]["value"], value);
      if phase == "b-omitted" {
        assert!(
          self.output("processor-b").lines().any(|line| line == format!("omitted {sequence}")),
          "B has not confirmed receipt of source sequence {sequence}"
        );
      }
    }
    Ok(())
  }

  async fn wait_for_b_omissions(&self) -> Result<()> {
    let phase = "b-omitted";
    self.phase(phase)?;
    timeout(Duration::from_secs(10), async {
      loop {
        let a = self.samples("observer-a", "result", phase);
        let source = self.samples("source", "source", phase);
        let omitted = self.output("processor-b");
        let n = a
          .iter()
          .filter(|(sequence, value)| {
            source.get(*sequence).is_some_and(|input| **value == input + 1)
              && omitted.lines().any(|line| line == format!("omitted {sequence}"))
          })
          .count();
        if n >= 5 {
          break;
        }
        sleep(Duration::from_millis(25)).await;
      }
    })
    .await
    .map_err(|_| io::Error::other("native A outputs and B-confirmed omissions did not converge"))?;
    // Keep the phase until both independently observed DDS streams have settled.
    sleep(Duration::from_millis(200)).await;
    Ok(())
  }

  fn assert_isolated(&self) {
    for role in ["source", "observer-a", "observer-b"] {
      let output = self.output(role);
      assert!(!output.contains("unexpected-"), "{output}");
    }
  }
}

impl Drop for Fixture {
  fn drop(&mut self) {
    for peer in &mut self.peers {
      let _ = peer.kill();
      let _ = peer.wait();
    }
    let _ = fs::remove_dir_all(&self.dir);
  }
}

fn runtime(name: &str, domain_id: u8) -> Result<EmbeddedRosRuntime> {
  Ok(EmbeddedRosRuntime::start(
    name,
    GatewayConfig { domain_id, support_row: SUPPORT_ROW_J_FT, ..GatewayConfig::default() },
  )?)
}

fn installed_string_rihs() -> Result<String> {
  let prefix =
    std::env::var_os("ROS_PREFIX").map_or_else(|| PathBuf::from("/opt/ros/jazzy"), PathBuf::from);
  let artifact = fs::read(prefix.join("share/std_msgs/msg/String.json"))?;
  let description: serde_json::Value = serde_json::from_slice(&artifact)?;
  let rihs = description["type_hashes"]
    .as_array()
    .and_then(|values| values.iter().find(|entry| entry["type_name"] == STRING))
    .and_then(|entry| entry["hash_string"].as_str())
    .ok_or_else(|| io::Error::other("String.json is missing the installed String RIHS"))?;
  Ok(rihs.to_owned())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Jazzy/Fast DDS installation and native rclpy peers"]
async fn compare_two_native_shadow_processors_on_one_live_source() -> Result<()> {
  let source_id: u8 = std::env::var("RCLWEB_SHADOW_COMPARISON_TEST_DOMAIN")
    .unwrap_or_else(|_| "85".to_owned())
    .parse()?;
  let a_id = source_id.checked_add(1).ok_or_else(|| io::Error::other("domain overflow"))?;
  let b_id = source_id.checked_add(2).ok_or_else(|| io::Error::other("domain overflow"))?;
  let fixture = Fixture::start(source_id, a_id, b_id)?;
  for role in ["source", "observer-a", "observer-b", "processor-a", "processor-b"] {
    fixture.wait_for(role, "ready").await?;
  }
  let source = runtime("shadow_comparison_source", source_id)?;
  let a = runtime("shadow_comparison_a", a_id)?;
  let b = runtime("shadow_comparison_b", b_id)?;
  let fingerprint = installed_string_rihs()?;
  let spec =
    || ShadowTopicSpec { source_topic: SENSOR, type_name: STRING, expected_rihs: &fingerprint };
  fixture.wait_for("source", "source idle:").await?;
  assert!(source.attach_shadow_comparison(&a, &a, spec()).await.is_err());
  let a_alias = runtime("shadow_comparison_a_alias", a_id)?;
  let aliased = source
    .attach_shadow_comparison(&a, &a_alias, spec())
    .await
    .err()
    .expect("different runtime owners must not alias a target DDS domain");
  assert_eq!(aliased.code, 12);
  assert!(aliased.message.contains("three distinct DDS domains"));
  timeout(Duration::from_secs(10), a_alias.shutdown()).await??;
  assert!(source.attach_shadow_comparison(&a, &source, spec()).await.is_err());
  let absent_id = source_id.checked_add(3).ok_or_else(|| io::Error::other("domain overflow"))?;
  let absent = runtime("shadow_comparison_no_reader", absent_id)?;
  fixture.phase("no-reader")?;
  let missing = source
    .attach_shadow_comparison(&a, &absent, spec())
    .await
    .err()
    .expect("partial comparison must not activate when B has no native reader");
  assert_eq!(missing.code, 11, "{missing}");
  assert!(fixture.samples("source", "source", "no-reader").len() >= 5);
  assert!(
    fixture.samples("observer-a", "result", "no-reader").is_empty(),
    "A received before both sides were ready"
  );
  timeout(Duration::from_secs(10), absent.shutdown()).await??;
  let (route_a, route_b) = source.attach_shadow_comparison(&a, &b, spec()).await?;
  assert_eq!(route_a.target_topic(), SHADOW_SENSOR);
  assert_eq!(route_b.target_topic(), SHADOW_SENSOR);
  fixture.phase("both")?;
  fixture.compare("both").await?;
  fixture.verify_paired_report("both")?;
  for route in [&route_a, &route_b] {
    let stats = route.comparison_stats().expect("comparison counters");
    assert!(stats.active && stats.published >= 3, "{stats:?}");
  }

  fixture.wait_for_b_omissions().await?;
  fixture.verify_one_sided_report("b-omitted", ShadowSide::A)?;
  route_a.detach().await?;
  fixture.verify_only_b("a-detached").await?;
  fixture.verify_one_sided_report("a-detached", ShadowSide::B)?;
  timeout(Duration::from_secs(10), b.shutdown()).await??;
  fixture.phase("b-closed")?;
  fixture.wait_for("source", "source b-closed:").await?;
  sleep(Duration::from_millis(600)).await;
  assert!(fixture.samples("source", "source", "b-closed").len() >= 5);
  assert!(fixture.samples("observer-b", "result", "b-closed").is_empty());
  assert!(fixture.samples("observer-a", "result", "b-closed").is_empty());
  drop(route_b);
  timeout(Duration::from_secs(10), source.shutdown()).await??;
  timeout(Duration::from_secs(10), a.shutdown()).await??;
  fixture.assert_isolated();
  println!(
    "shadow-comparison: A/B returned different native results for identical source sequence; B continued after A detached"
  );
  Ok(())
}
