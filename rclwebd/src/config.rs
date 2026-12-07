//! Gateway configuration for the R1 walking skeleton.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Protocol absolute ceilings (registry `absolute_limits`).
pub const MAX_CHANNELS_CEILING: u32 = 65_535;
pub const MAX_SESSION_BYTES_CEILING: u64 = 4_294_967_296;
pub const MAX_MESSAGE_BYTES_CEILING: u32 = 67_108_864;
pub const MAX_CONTROL_PAYLOAD_BYTES_CEILING: u32 = 1_048_576;

/// One adapter support row identity for this gateway process ([ADR 0008](../../docs/adr/0008-one-adapter-row-per-gateway-process.md)).
///
/// Immutable for the running process: SessionReady, ChannelReady, graph, and
/// OpenChannel validation all carry `id`. Humble rows (`H-*`) use
/// `rclweb-schema-v1` OpenChannel identity; Jazzy rows (`J-*`) use
/// `rep2011-rihs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupportRow {
  pub id: &'static str,
  pub ros_distro: &'static str,
  pub rmw_identifier: &'static str,
}

impl SupportRow {
  /// Schema identity scheme for OpenChannel / graph placeholders on this row.
  #[must_use]
  pub fn schema_scheme(self) -> &'static str {
    if self.id.starts_with('H') { "rclweb-schema-v1" } else { "rep2011-rihs" }
  }
}

/// Jazzy + Fast DDS (Phase 1 default gated row).
pub const SUPPORT_ROW_J_FT: SupportRow =
  SupportRow { id: "J-FT", ros_distro: "jazzy", rmw_identifier: "rmw_fastrtps_cpp" };

/// Humble + Fast DDS (R3-03 delivery-gated row).
pub const SUPPORT_ROW_H_FT: SupportRow =
  SupportRow { id: "H-FT", ros_distro: "humble", rmw_identifier: "rmw_fastrtps_cpp" };

/// Jazzy + Cyclone DDS (R4-03 remaining-row live lane).
pub const SUPPORT_ROW_J_CY: SupportRow =
  SupportRow { id: "J-CY", ros_distro: "jazzy", rmw_identifier: "rmw_cyclonedds_cpp" };

/// Jazzy + Zenoh (R4-03 remaining-row live lane).
pub const SUPPORT_ROW_J_ZN: SupportRow =
  SupportRow { id: "J-ZN", ros_distro: "jazzy", rmw_identifier: "rmw_zenoh_cpp" };

/// Humble + Cyclone DDS (R4-03 remaining-row live lane).
pub const SUPPORT_ROW_H_CY: SupportRow =
  SupportRow { id: "H-CY", ros_distro: "humble", rmw_identifier: "rmw_cyclonedds_cpp" };

/// Humble + Zenoh (R4-03 remaining-row live lane).
pub const SUPPORT_ROW_H_ZN: SupportRow =
  SupportRow { id: "H-ZN", ros_distro: "humble", rmw_identifier: "rmw_zenoh_cpp" };

/// Parse `RCLWEBD_SUPPORT_ROW` (`J-FT` default; all six Phase 1 rows accepted).
#[must_use]
pub fn parse_support_row(id: &str) -> Option<SupportRow> {
  match id.trim() {
    "J-FT" => Some(SUPPORT_ROW_J_FT),
    "J-CY" => Some(SUPPORT_ROW_J_CY),
    "J-ZN" => Some(SUPPORT_ROW_J_ZN),
    "H-FT" => Some(SUPPORT_ROW_H_FT),
    "H-CY" => Some(SUPPORT_ROW_H_CY),
    "H-ZN" => Some(SUPPORT_ROW_H_ZN),
    _ => None,
  }
}

/// Derive the support row from a sourced ROS environment (`ROS_DISTRO` +
/// `RMW_IMPLEMENTATION`) when `RCLWEBD_SUPPORT_ROW` is unset ([ADR 0018](../../docs/adr/0018-prebuilt-gateway-distribution.md)).
///
/// `None` / empty inputs use the historical defaults (no distro → J-FT, no
/// RMW → Fast DDS, matching the `rmw_implementation` shim). An explicit but
/// unsupported distro or RMW is an error so start-up names the six rows
/// instead of silently probing the wrong one. The adapter probe remains the
/// consistency authority; this only chooses the default.
pub fn detect_support_row(distro: Option<&str>, rmw: Option<&str>) -> Result<SupportRow, String> {
  let distro = distro.map(str::trim).filter(|s| !s.is_empty());
  let rmw = rmw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("rmw_fastrtps_cpp");
  let Some(distro) = distro else {
    if rmw == SUPPORT_ROW_J_FT.rmw_identifier {
      return Ok(SUPPORT_ROW_J_FT);
    }
    return Err(format!(
      "no support row for RMW_IMPLEMENTATION={rmw:?} without ROS_DISTRO; \
       source a ROS 2 environment or set RCLWEBD_SUPPORT_ROW explicitly"
    ));
  };
  let rows = [
    SUPPORT_ROW_J_FT,
    SUPPORT_ROW_J_CY,
    SUPPORT_ROW_J_ZN,
    SUPPORT_ROW_H_FT,
    SUPPORT_ROW_H_CY,
    SUPPORT_ROW_H_ZN,
  ];
  rows.into_iter().find(|row| row.ros_distro == distro && row.rmw_identifier == rmw).ok_or_else(
    || {
      format!(
        "no support row for ROS_DISTRO={distro:?} with RMW_IMPLEMENTATION={rmw:?}; \
         supported rows are J-FT, J-CY, J-ZN (jazzy) and H-FT, H-CY, H-ZN (humble) — \
         set RCLWEBD_SUPPORT_ROW explicitly to override"
      )
    },
  )
}

/// Resolve the process support row from the environment: explicit
/// `RCLWEBD_SUPPORT_ROW` wins (empty counts as unset); otherwise derive via
/// [`detect_support_row`]. `Err` carries a start-up message.
pub fn support_row_from_env() -> Result<SupportRow, String> {
  match std::env::var("RCLWEBD_SUPPORT_ROW") {
    Ok(raw) if !raw.trim().is_empty() => parse_support_row(&raw).ok_or_else(|| {
      format!(
        "unsupported RCLWEBD_SUPPORT_ROW={raw:?}; expected one of \
         J-FT, J-CY, J-ZN, H-FT, H-CY, H-ZN"
      )
    }),
    _ => detect_support_row(
      std::env::var("ROS_DISTRO").ok().as_deref(),
      std::env::var("RMW_IMPLEMENTATION").ok().as_deref(),
    ),
  }
}

/// Which transport is carrying the current R2WP session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTransport {
  BinaryWebSocket,
  WebTransportHttp3,
}

/// Gateway configuration. Authenticate is off by default (R1–R3 accept-all).
/// `oidc` is opt-in; the production tenant and SROS2 keystore remain D-04.
/// Operations endpoints and drain timeout are R4-02.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
  pub gateway_instance_id: String,
  /// Bound support row for this process (ADR 0008: one row per process).
  pub support_row: SupportRow,
  /// Single ROS domain served in R1 (multi-domain rows return later).
  pub domain_id: u8,
  pub policy_revision: String,
  pub adapter_abi_version: String,
  /// Server hard limits (each capped by the protocol ceiling).
  pub max_channels: u32,
  pub max_session_bytes: u64,
  pub max_message_bytes: u32,
  pub max_control_payload_bytes: u32,
  /// Per-connection sample write-queue depth (max framed samples waiting
  /// for WebSocket write). Best-effort uses latest-wins when full.
  pub sample_queue_depth: usize,
  /// Per-connection byte budget for the sample write queue.
  pub sample_queue_max_bytes: usize,
  /// Opt-in ADR 0011 local-dev TLS (auto-mint ECDSA P-256, advertise SPKI).
  /// Default false — production PKI unchanged.
  pub local_dev_tls_enabled: bool,
  /// When true, ServerHello AND-negotiates `webtransport_http3` if the client
  /// offers it. Together with local-dev TLS (and `--features webtransport`)
  /// starts the WT accept loop.
  pub offer_webtransport: bool,
  /// UDP bind for the WebTransport listener. When `RCLWEBD_WT_BIND` is
  /// unset, [`default_webtransport_bind`] copies the HTTP bind host and
  /// uses port [`DEFAULT_WEBTRANSPORT_PORT`].
  pub webtransport_bind: String,
  /// Authenticate evaluation. Default [`crate::auth::AuthMode::Off`] leaves
  /// the R1–R3 accept-all path unchanged. `oidc` is opt-in.
  pub auth_mode: crate::auth::AuthMode,
  /// Required when [`Self::auth_mode`] is `Oidc`.
  pub oidc: Option<crate::auth::OidcSettings>,
  /// Enable bounded, authenticated subscription-only WS resume on J-FT.
  /// Other support rows retain ordinary session behavior.
  pub offer_subscription_resume: bool,
  /// OpenChannel authorization. Default [`crate::acl::AclMode::Off`] admits
  /// every channel (R1–R3). `enforce` is opt-in default-deny.
  pub acl_mode: crate::acl::AclMode,
  /// Required when [`Self::acl_mode`] is `Enforce`.
  pub acl: Option<crate::acl::AclPolicy>,
  /// Seconds to wait for live sessions after drain (SIGTERM / ctrl_c).
  pub drain_timeout_secs: u64,
  /// When true, HTTP responses include COOP/COEP/CORP (browser isolation).
  pub isolation_headers: bool,
  /// Allowed CORS origins for HTTP ops and `/local-dev/tls`. Empty = none.
  pub cors_origins: Vec<String>,
  /// Audit sink. Default is stderr JSON lines; file is opt-in.
  pub audit: crate::audit::AuditSink,
}

impl Default for GatewayConfig {
  fn default() -> Self {
    Self {
      gateway_instance_id: format!("rclwebd-{:016x}", entropy64()),
      support_row: SUPPORT_ROW_J_FT,
      domain_id: 0,
      policy_revision: "r1-dev".to_owned(),
      adapter_abi_version: crate::adapter::ABI_VERSION_STRING.to_owned(),
      max_channels: MAX_CHANNELS_CEILING,
      max_session_bytes: MAX_SESSION_BYTES_CEILING,
      max_message_bytes: MAX_MESSAGE_BYTES_CEILING,
      max_control_payload_bytes: MAX_CONTROL_PAYLOAD_BYTES_CEILING,
      sample_queue_depth: 256,
      sample_queue_max_bytes: 4 * 1024 * 1024,
      local_dev_tls_enabled: false,
      offer_webtransport: false,
      webtransport_bind: default_webtransport_bind("127.0.0.1:8794"),
      auth_mode: crate::auth::AuthMode::Off,
      oidc: None,
      offer_subscription_resume: false,
      acl_mode: crate::acl::AclMode::Off,
      acl: None,
      drain_timeout_secs: 15,
      isolation_headers: false,
      cors_origins: Vec::new(),
      audit: crate::audit::AuditSink::stderr(),
    }
  }
}

/// Default HTTP listen port (`RCLWEBD_BIND`).
pub const DEFAULT_HTTP_PORT: u16 = 8794;
/// Default WebTransport UDP port (`RCLWEBD_WT_BIND`).
pub const DEFAULT_WEBTRANSPORT_PORT: u16 = 4433;

/// When `RCLWEBD_WT_BIND` is unset, listen on the HTTP bind host at UDP 4433.
///
/// Containers already use `RCLWEBD_BIND=0.0.0.0:8794`; deriving the WT host
/// from that address is what makes intranet clients reach the accept loop.
/// A host default of `127.0.0.1:8794` stays loopback WT.
#[must_use]
pub fn default_webtransport_bind(http_bind: &str) -> String {
  let bind = http_bind.trim();
  if let Ok(addr) = bind.parse::<std::net::SocketAddr>() {
    return std::net::SocketAddr::new(addr.ip(), DEFAULT_WEBTRANSPORT_PORT).to_string();
  }
  if let Some(host) = host_of_bind(bind) {
    return format!("{host}:{DEFAULT_WEBTRANSPORT_PORT}");
  }
  format!("127.0.0.1:{DEFAULT_WEBTRANSPORT_PORT}")
}

fn host_of_bind(bind: &str) -> Option<String> {
  if let Some(rest) = bind.strip_prefix('[') {
    let (host, after) = rest.split_once(']')?;
    if after.is_empty() || after.starts_with(':') {
      return Some(format!("[{host}]"));
    }
    return None;
  }
  // Unbracketed IPv6 has more than one colon; do not treat it as host:port.
  if bind.matches(':').count() > 1 {
    return None;
  }
  let (host, _port) = bind.rsplit_once(':')?;
  if host.is_empty() {
    return None;
  }
  Some(host.to_owned())
}

/// Intranet WT: a laptop page at `http://localhost:4173` fetching
/// `http://robot:8794/local-dev/tls` is cross-origin. When WT + local-dev
/// TLS are on and the operator left CORS empty, allow any origin.
#[must_use]
pub fn implied_local_dev_cors(
  offer_webtransport: bool,
  local_dev_tls: bool,
  configured: &[String],
) -> Option<Vec<String>> {
  if offer_webtransport && local_dev_tls && configured.is_empty() {
    Some(vec!["*".to_owned()])
  } else {
    None
  }
}

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

fn entropy64() -> u64 {
  let nanos =
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
  let count = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
  // SplitMix64 finalizer over time + counter: unique, not security material
  // (session identity/resume trust is R4 scope).
  let mut z = nanos
    .wrapping_add(count.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    .wrapping_add(std::process::id() as u64);
  z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
  z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
  z ^ (z >> 31)
}

/// Fresh opaque 32-byte session id.
#[must_use]
pub fn new_session_id() -> [u8; 32] {
  let mut out = [0u8; 32];
  for chunk in 0..4 {
    out[chunk * 8..(chunk + 1) * 8].copy_from_slice(&entropy64().to_be_bytes());
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn parse_accepts_all_six_phase1_rows() {
    let expected = [
      ("J-FT", "jazzy", "rmw_fastrtps_cpp", "rep2011-rihs"),
      ("J-CY", "jazzy", "rmw_cyclonedds_cpp", "rep2011-rihs"),
      ("J-ZN", "jazzy", "rmw_zenoh_cpp", "rep2011-rihs"),
      ("H-FT", "humble", "rmw_fastrtps_cpp", "rclweb-schema-v1"),
      ("H-CY", "humble", "rmw_cyclonedds_cpp", "rclweb-schema-v1"),
      ("H-ZN", "humble", "rmw_zenoh_cpp", "rclweb-schema-v1"),
    ];
    for (id, distro, rmw, scheme) in expected {
      let row = parse_support_row(id).unwrap_or_else(|| panic!("row {id} must parse"));
      assert_eq!(row.id, id);
      assert_eq!(row.ros_distro, distro);
      assert_eq!(row.rmw_identifier, rmw);
      assert_eq!(row.schema_scheme(), scheme);
    }
  }

  #[test]
  fn parse_rejects_unknown_rows() {
    assert!(parse_support_row("").is_none());
    assert!(parse_support_row("J-XX").is_none());
    assert!(parse_support_row("j-ft").is_none());
  }

  #[test]
  fn detect_derives_all_six_rows_from_env_pairs() {
    let expected = [
      ("jazzy", "rmw_fastrtps_cpp", "J-FT"),
      ("jazzy", "rmw_cyclonedds_cpp", "J-CY"),
      ("jazzy", "rmw_zenoh_cpp", "J-ZN"),
      ("humble", "rmw_fastrtps_cpp", "H-FT"),
      ("humble", "rmw_cyclonedds_cpp", "H-CY"),
      ("humble", "rmw_zenoh_cpp", "H-ZN"),
    ];
    for (distro, rmw, id) in expected {
      let row = detect_support_row(Some(distro), Some(rmw))
        .unwrap_or_else(|e| panic!("{distro}+{rmw} must detect: {e}"));
      assert_eq!(row.id, id);
    }
  }

  #[test]
  fn detect_defaults_without_a_sourced_environment() {
    assert_eq!(detect_support_row(None, None).unwrap().id, "J-FT");
    assert_eq!(detect_support_row(Some(""), Some("  ")).unwrap().id, "J-FT");
    // No distro but an explicit RMW keeps the historical J-FT default only
    // when the RMW matches; otherwise there is no row to pick.
    assert_eq!(detect_support_row(None, Some("rmw_fastrtps_cpp")).unwrap().id, "J-FT");
  }

  #[test]
  fn detect_rejects_unknown_distro_or_rmw() {
    let err = detect_support_row(Some("iron"), None).unwrap_err();
    assert!(err.contains("iron"), "message names the distro: {err}");
    assert!(err.contains("RCLWEBD_SUPPORT_ROW"), "message names the override: {err}");
    let err = detect_support_row(Some("jazzy"), Some("rmw_connextdds")).unwrap_err();
    assert!(err.contains("rmw_connextdds"), "message names the rmw: {err}");
    // Unset distro with an unsupported RMW cannot silently fall back to J-FT.
    assert!(detect_support_row(None, Some("rmw_connextdds")).is_err());
  }

  #[test]
  fn detect_trims_whitespace() {
    let row = detect_support_row(Some("  humble\n"), Some(" rmw_cyclonedds_cpp ")).unwrap();
    assert_eq!(row.id, "H-CY");
  }

  #[test]
  fn default_wt_bind_copies_http_host() {
    assert_eq!(default_webtransport_bind("127.0.0.1:8794"), "127.0.0.1:4433");
    assert_eq!(default_webtransport_bind("0.0.0.0:8794"), "0.0.0.0:4433");
    assert_eq!(default_webtransport_bind("[::]:8794"), "[::]:4433");
    assert_eq!(default_webtransport_bind("[::1]:8794"), "[::1]:4433");
    assert_eq!(default_webtransport_bind("localhost:8794"), "localhost:4433");
    assert_eq!(default_webtransport_bind("192.168.1.10:9000"), "192.168.1.10:4433");
    assert_eq!(default_webtransport_bind("  10.0.0.5:8794  "), "10.0.0.5:4433");
  }

  #[test]
  fn default_wt_bind_falls_back_when_bind_is_not_host_port() {
    assert_eq!(default_webtransport_bind(""), "127.0.0.1:4433");
    assert_eq!(default_webtransport_bind("::1"), "127.0.0.1:4433");
  }

  #[test]
  fn implied_cors_only_when_wt_and_tls_and_unset() {
    assert_eq!(implied_local_dev_cors(true, true, &[]), Some(vec!["*".to_owned()]));
    assert_eq!(implied_local_dev_cors(true, true, &["https://app".to_owned()]), None);
    assert_eq!(implied_local_dev_cors(false, true, &[]), None);
    assert_eq!(implied_local_dev_cors(true, false, &[]), None);
  }
}
