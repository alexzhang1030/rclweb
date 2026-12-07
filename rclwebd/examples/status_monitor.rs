//! Local Jazzy status monitor: one HTTP server, browser SDK, and read-only ROS subscription.

use axum::Router;
use axum::extract::{Path as RoutePath, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use rclwebd::ros::EmbeddedRosRuntime;
use rclwebd::{AclMode, AclOperation, AclPolicy, AclRule, GatewayConfig, SUPPORT_ROW_J_FT};
use std::io;
use std::path::{Component, Path, PathBuf};

// The public browser SDK opens channels in ROS domain 0.
const SDK_DOMAIN_ID: u8 = 0;

#[derive(Clone)]
struct SdkAssets {
  dist: PathBuf,
  wasm: PathBuf,
}

async fn sdk_asset(
  State(assets): State<SdkAssets>,
  RoutePath(asset): RoutePath<String>,
) -> Response {
  if asset == "rclweb.wasm" {
    return sdk_file(&assets.wasm, "application/wasm");
  }
  let relative = Path::new(&asset);
  if relative.extension().and_then(|value| value.to_str()) != Some("js")
    || relative.components().any(|part| !matches!(part, Component::Normal(_)))
  {
    return StatusCode::NOT_FOUND.into_response();
  }
  sdk_file(&assets.dist.join(relative), "text/javascript; charset=utf-8")
}

fn sdk_file(path: &Path, mime: &'static str) -> Response {
  match std::fs::read(path) {
    Ok(bytes) => {
      ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-store")], bytes).into_response()
    }
    Err(_) => StatusCode::NOT_FOUND.into_response(),
  }
}

fn gateway_config() -> GatewayConfig {
  GatewayConfig {
    gateway_instance_id: "status-monitor".to_owned(),
    support_row: SUPPORT_ROW_J_FT,
    domain_id: SDK_DOMAIN_ID,
    policy_revision: "status-monitor-read-only".to_owned(),
    acl_mode: AclMode::Enforce,
    acl: Some(AclPolicy {
      revision: Some("status-monitor-read-only".to_owned()),
      rules: vec![AclRule {
        subjects: vec!["anonymous".to_owned()],
        operations: vec![AclOperation::Subscribe],
        names: vec!["/status".to_owned()],
      }],
    }),
    ..GatewayConfig::default()
  }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
  // The launcher runs in the repository root; do not embed checkout paths in the binary.
  let assets = SdkAssets {
    dist: PathBuf::from("typescript/dist"),
    wasm: PathBuf::from("typescript/wasm/rclweb.wasm"),
  };
  for path in
    [assets.dist.join("index.js"), assets.dist.join("worker/io-worker.js"), assets.wasm.clone()]
  {
    if !path.is_file() {
      return Err(
        io::Error::other(format!("missing {}; build rcl-web first", path.display())).into(),
      );
    }
  }

  let runtime = EmbeddedRosRuntime::start("status_monitor", gateway_config())?;
  let session_router = runtime.session_router();
  let listener = tokio::net::TcpListener::bind(
    std::env::var("RCLWEB_STATUS_BIND").unwrap_or_else(|_| "127.0.0.1:4173".to_owned()),
  )
  .await?;
  let app = Router::new()
    .route("/", get(|| async { Html(include_str!("status_monitor.html")) }))
    .route("/sdk/{*asset}", get(sdk_asset))
    .with_state(assets)
    .merge(session_router);
  println!("status-monitor: http://{} (Jazzy, ROS domain {SDK_DOMAIN_ID})", listener.local_addr()?);
  axum::serve(listener, app)
    .with_graceful_shutdown(async {
      let _ = tokio::signal::ctrl_c().await;
      if let Err(error) = runtime.shutdown().await {
        eprintln!("status monitor shutdown: {error}");
      }
    })
    .await?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn monitor_acl_only_admits_status_subscriptions() {
    let config = gateway_config();
    assert_eq!(config.domain_id, 0);
    assert_eq!(config.acl_mode, AclMode::Enforce);
    let acl = config.acl.expect("read-only ACL");
    assert!(acl.allow("anonymous", AclOperation::Subscribe, "/status"));
    assert!(!acl.allow("anonymous", AclOperation::Publish, "/status"));
    assert!(!acl.allow("anonymous", AclOperation::Subscribe, "/other"));
  }
}
