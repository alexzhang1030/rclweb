//! Select the native ROS headers and libraries only when `ros` is enabled.
//! Jazzy uses the vendored FFI; Humble needs bindgen-cli and libclang to
//! generate from its actual headers in OUT_DIR, including for packaged builds.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
  println!("cargo:rerun-if-changed=build.rs");
  println!("cargo:rerun-if-env-changed=CARGO_FEATURE_ROS");
  println!("cargo:rustc-check-cfg=cfg(rclwebd_humble_bindings)");
  if env::var_os("CARGO_FEATURE_ROS").is_none() {
    return;
  }
  for var in [
    "ROS_PREFIX",
    "AMENT_PREFIX_PATH",
    "ROS_DISTRO",
    "BINDGEN_EXTRA_CLANG_ARGS",
    "LIBCLANG_PATH",
    "PATH",
  ] {
    println!("cargo:rerun-if-env-changed={var}");
  }

  let prefix = env::var_os("ROS_PREFIX")
    .filter(|p| !p.is_empty())
    .map(PathBuf::from)
    .or_else(|| {
      env::var_os("AMENT_PREFIX_PATH")
        .and_then(|v| env::split_paths(&v).find(|p| !p.as_os_str().is_empty()))
    })
    .unwrap_or_else(|| PathBuf::from("/opt/ros/jazzy"));
  let lib_dir = prefix.join("lib");
  assert!(
    lib_dir.join("librcl.so").is_file(),
    "feature `ros` requires librcl.so at {} (source ROS or set ROS_PREFIX to the base ROS installation)",
    lib_dir.display()
  );

  // Read the installation's data marker; never source or evaluate a script
  // from a dependency build, and never guess the ABI from a directory name.
  let marker = prefix.join("share/ros_environment/environment/1.ros_distro.dsv");
  println!("cargo:rerun-if-changed={}", marker.display());
  let marker_contents = fs::read_to_string(&marker).unwrap_or_else(|err| {
    panic!(
      "cannot read ROS distro marker {}: {err}; set ROS_PREFIX to the base ROS installation",
      marker.display()
    )
  });
  let distro = match marker_contents.trim() {
    "set;ROS_DISTRO;jazzy" => "jazzy",
    "set;ROS_DISTRO;humble" => "humble",
    _ => panic!("unsupported ROS distro marker at {}; expected Jazzy or Humble", marker.display()),
  };
  if let Some(expected) = env::var_os("ROS_DISTRO").filter(|v| !v.is_empty()) {
    assert!(
      expected == distro,
      "ROS ABI mismatch: ROS_DISTRO={} but {} supplies {distro}; source the matching setup or correct ROS_PREFIX",
      expected.to_string_lossy(),
      prefix.display()
    );
  }
  assert_eq!(
    env::var_os("HOST"),
    env::var_os("TARGET"),
    "native `ros` FFI requires building for the ROS prefix's host target; use the target-architecture ROS build environment"
  );
  println!("cargo:rustc-env=RCLWEBD_COMPILED_ROS_DISTRO={distro}");

  if distro == "humble" {
    let ffi = PathBuf::from("src/ros/ffi");
    let output =
      PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR")).join("rcl-bindings.rs");
    for input in [ffi.join("generate-bindings.sh"), ffi.join("wrapper.h"), prefix.join("include")] {
      println!("cargo:rerun-if-changed={}", input.display());
    }
    let status = Command::new("bash")
      .arg(ffi.join("generate-bindings.sh"))
      .arg(&prefix)
      .arg(output)
      .status()
      .expect("launch Humble binding generation (requires Bash, bindgen-cli and libclang)");
    assert!(
      status.success(),
      "Humble binding generation failed: install libclang and bindgen-cli, and use a Humble prefix with native headers"
    );
    println!("cargo:rustc-cfg=rclwebd_humble_bindings");
  }

  println!("cargo:rustc-link-search=native={}", lib_dir.display());
  for lib in ["rcl", "rcl_action", "rcutils", "rmw", "rmw_implementation", "rosidl_runtime_c", "dl"]
  {
    println!("cargo:rustc-link-lib=dylib={lib}");
  }
}
