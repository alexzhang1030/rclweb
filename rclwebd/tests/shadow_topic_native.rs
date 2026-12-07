#![cfg(feature = "ros")]

use rclwebd::{
  BackendError, GatewayConfig, SUPPORT_ROW_J_FT,
  ros::{EmbeddedRosRuntime, ShadowTopic, ShadowTopicSpec},
};
use std::{
  error::Error,
  fs::{self, File},
  io,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  time::Duration,
};
use tokio::time::{Instant, sleep, timeout};

const SENSOR: &str = "/rclweb_fixture/sensor";
const SHADOW_SENSOR: &str = "/rclweb_shadow/rclweb_fixture/sensor";
const REVERSE: &str = "/rclweb_shadow/rclweb_fixture/reverse";
const STRING: &str = "std_msgs/msg/String";
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

struct Fixture {
  dir: PathBuf,
  peers: Vec<Child>,
}

impl Fixture {
  fn start(source: u8, shadow: u8) -> Result<Self> {
    let dir = std::env::temp_dir().join(format!("rclweb-shadow-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let mut fixture = Self { dir, peers: Vec::new() };
    fixture.phase("idle")?;
    let python = std::env::var_os("RCLWEB_SHADOW_PYTHON").ok_or_else(|| {
      io::Error::other("run bash examples/shadow-topic/run.sh to configure the native peer")
    })?;
    let script =
      Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/shadow-topic/native_peer.py");
    for (role, domain) in [("source", source), ("shadow", shadow)] {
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

  async fn assert_stopped(&self, phase: &str) -> Result<()> {
    self.phase(phase)?;
    let first = self.wait_for("source", &format!("source sensor:{phase}:")).await?;
    let sequence = first.parse::<u64>()?;
    timeout(Duration::from_secs(5), async {
      let prefix = format!("source sensor:{phase}:");
      loop {
        if self.output("source").lines().any(|line| {
          line
            .strip_prefix(&prefix)
            .and_then(|tail| tail.parse::<u64>().ok())
            .is_some_and(|current| current >= sequence + 8)
        }) {
          break;
        }
        sleep(Duration::from_millis(25)).await;
      }
    })
    .await
    .map_err(|_| io::Error::other(format!("source did not continue in phase {phase}")))?;
    let output = self.output("shadow");
    assert!(!output.contains(&format!("shadow sensor:{phase}:")), "{output}");
    Ok(())
  }

  fn assert_isolated(&self) {
    for role in ["source", "shadow"] {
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

fn assert_rejected(result: std::result::Result<ShadowTopic, BackendError>, code: u8, reason: &str) {
  let error = result.err().expect("unsafe shadow attachment was accepted");
  assert_eq!(error.code, code, "{error}");
  assert!(error.message.contains(reason), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Jazzy/Fast DDS installation and native rclpy peers"]
async fn checked_shadow_topic_forwards_only_while_attached() -> Result<()> {
  let source_id: u8 =
    std::env::var("RCLWEB_SHADOW_TEST_DOMAIN").unwrap_or_else(|_| "83".to_owned()).parse()?;
  let shadow_id = source_id.checked_add(1).ok_or_else(|| io::Error::other("domain overflow"))?;
  let fixture = Fixture::start(source_id, shadow_id)?;
  fixture.wait_for("source", "ready").await?;
  fixture.wait_for("shadow", "ready").await?;
  let source = runtime("shadow_fixture_source_host", source_id)?;
  let shadow = runtime("shadow_fixture_target_host", shadow_id)?;
  let fingerprint = installed_string_rihs()?;
  let spec =
    || ShadowTopicSpec { source_topic: SENSOR, type_name: STRING, expected_rihs: &fingerprint };

  assert_rejected(source.attach_shadow_topic(&source, spec()).await, 12, "distinct DDS domains");
  assert_rejected(
    shadow.attach_shadow_topic(&source, ShadowTopicSpec { source_topic: REVERSE, ..spec() }).await,
    12,
    "reserved shadow namespace",
  );
  assert_rejected(
    source
      .attach_shadow_topic(
        &shadow,
        ShadowTopicSpec {
          expected_rihs: "RIHS01_1000000000000000000000000000000000000000000000000000000000000000",
          ..spec()
        },
      )
      .await,
    10,
    "schema_mismatch",
  );
  fixture.assert_stopped("before").await?;
  for (conflict, code, reason) in
    [("publisher-conflict", 12, "native publisher"), ("qos-conflict", 11, "compatible QoS")]
  {
    fixture.assert_stopped(conflict).await?;
    fixture.wait_for("shadow", &format!("phase {conflict}")).await?;
    assert_rejected(source.attach_shadow_topic(&shadow, spec()).await, code, reason);
    assert!(!fixture.output("shadow").contains(&format!("shadow sensor:{conflict}:")));
  }
  fixture.assert_stopped("conflicts-removed").await?;

  // Native graph discovery is async even on localhost; retry actual attachment
  // after unchanged rejection until the test budget expires (never allow open
  // failures to turn into a false pass).
  let deadline = Instant::now() + Duration::from_secs(12);
  let route = loop {
    match source.attach_shadow_topic(&shadow, spec()).await {
      Ok(route) => break route,
      Err(err) if Instant::now() < deadline => {
        eprintln!("waiting for native route: {err}");
        sleep(Duration::from_millis(100)).await;
      }
      Err(err) => return Err(err.into()),
    }
  };
  assert_eq!(route.target_topic(), SHADOW_SENSOR);
  assert_rejected(
    source.attach_shadow_topic(&shadow, spec()).await,
    13,
    "already has a shadow route",
  );
  fixture.phase("attached")?;
  let sample = fixture.wait_for("shadow", "shadow sensor:attached:").await?;
  assert_eq!(fixture.wait_for("source", &format!("source sensor:attached:{sample}")).await?, "");
  fixture.phase("oversized")?;
  fixture.wait_for("source", "source oversized").await?;
  fixture.wait_for("shadow", "shadow sensor:oversized:").await?;
  assert!(!fixture.output("shadow").contains("shadow oversized"));
  route.detach().await?;
  fixture.assert_stopped("detached").await?;

  let route = source.attach_shadow_topic(&shadow, spec()).await?;
  fixture.phase("reattached")?;
  fixture.wait_for("shadow", "shadow sensor:reattached:").await?;
  timeout(Duration::from_secs(10), shadow.shutdown()).await??;
  fixture.assert_stopped("target-shutdown").await?;
  drop(route);

  let replacement = runtime("shadow_fixture_replacement_host", shadow_id)?;
  let route = source.attach_shadow_topic(&replacement, spec()).await?;
  fixture.phase("replacement")?;
  fixture.wait_for("shadow", "shadow sensor:replacement:").await?;
  timeout(Duration::from_secs(10), source.shutdown()).await??;
  fixture.assert_stopped("source-shutdown").await?;
  drop(route);
  timeout(Duration::from_secs(10), replacement.shutdown()).await??;
  fixture.assert_isolated();
  println!(
    "shadow-topic: checked Jazzy/Fast DDS, received while attached only; source continued after detach and both host shutdowns"
  );
  Ok(())
}
