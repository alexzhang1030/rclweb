//! Checked H-FT is a trusted installation receipt, not native type introspection.
use super::{
  MessageTypeSupport, message_type_support, parse_type_name, rosidl_message_type_support_t,
};
use rclweb::types::limits::{MAX_BUNDLE_BYTES, MAX_DEPENDENCY_EDGES, MAX_SOURCES_PER_BUNDLE};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
  format: String,
  bundle_sha256: String,
  libraries: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
  format: String,
  generator_revision: String,
  root_type_name: String,
  dependency_graph: Vec<Edge>,
  sources: Vec<Source>,
}

#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Edge {
  from: String,
  to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
  type_name: String,
  encoding: String,
  content: String,
}

#[repr(C)]
struct DlInfo {
  dli_fname: *const c_char,
  dli_fbase: *mut c_void,
  dli_sname: *const c_char,
  dli_saddr: *mut c_void,
}

unsafe extern "C" {
  fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
}

fn valid_segment(value: &str) -> bool {
  value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    && value.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn name_in_pkg(value: &str, package: &str) -> Option<String> {
  let (pkg, kind, name) = parse_type_name(value)?;
  (pkg == package && kind == "msg" && valid_segment(name)).then(|| name.to_owned())
}

fn read_bounded(path: &Path, max: usize) -> Option<Vec<u8>> {
  let file = File::open(path).ok()?;
  if !file.metadata().ok()?.is_file() {
    return None;
  }
  let mut bytes = Vec::new();
  file.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
  (bytes.len() <= max).then_some(bytes)
}

fn sha(bytes: &[u8]) -> String {
  format!("{:x}", Sha256::digest(bytes))
}

fn normalize_source(bytes: Vec<u8>) -> Option<String> {
  let text = String::from_utf8(bytes).ok()?.replace("\r\n", "\n").replace('\r', "\n");
  let lines: Vec<_> = text.split('\n').map(|line| line.trim_end_matches([' ', '\t'])).collect();
  let end = lines.iter().rposition(|line| !line.is_empty()).map_or(0, |i| i + 1);
  Some(format!("{}\n", lines[..end].join("\n")))
}

fn source_dependencies(content: &str, package: &str) -> Option<BTreeSet<String>> {
  let mut dependencies = BTreeSet::new();
  for line in content.lines() {
    let Some(token) = line.split('#').next()?.split_whitespace().next() else { continue };
    let token = token.split('[').next()?;
    let scalar = token.split("<=").next()?;
    if matches!(
      scalar,
      "bool"
        | "byte"
        | "char"
        | "float32"
        | "float64"
        | "int8"
        | "uint8"
        | "int16"
        | "uint16"
        | "int32"
        | "uint32"
        | "int64"
        | "uint64"
        | "string"
        | "wstring"
    ) {
      continue;
    }
    let typ = match token.split('/').collect::<Vec<_>>().as_slice() {
      [name] if valid_segment(name) => format!("{package}/msg/{name}"),
      [pkg, name] if *pkg == package && valid_segment(name) => format!("{package}/msg/{name}"),
      [pkg, "msg", name] if *pkg == package && valid_segment(name) => {
        format!("{package}/msg/{name}")
      }
      _ => return None,
    };
    dependencies.insert(typ);
  }
  Some(dependencies)
}

fn verify_bundle(bytes: &[u8], typ: &str, pkg: &str, prefix: &Path) -> Option<()> {
  let parsed: serde_json::Value = serde_json::from_slice(bytes).ok()?;
  let mut canonical = serde_json::to_vec(&parsed).ok()?;
  canonical.push(b'\n');
  if canonical != bytes {
    return None;
  }
  let bundle: Bundle = serde_json::from_value(parsed).ok()?;
  if bundle.format != "rclweb-schema-bundle-v1"
    || bundle.root_type_name != typ
    || bundle.generator_revision.is_empty()
    || bundle.generator_revision.len() > 128
    || bundle.sources.is_empty()
    || bundle.sources.len() > MAX_SOURCES_PER_BUNDLE
    || bundle.dependency_graph.len() > MAX_DEPENDENCY_EDGES
  {
    return None;
  }
  let mut sources = BTreeMap::new();
  let mut graph = Vec::new();
  let mut previous = None;
  for source in &bundle.sources {
    let short = name_in_pkg(&source.type_name, pkg)?;
    if source.encoding != "ROS2_INTERFACE_TEXT"
      || previous.is_some_and(|last| last >= &source.type_name)
    {
      return None;
    }
    previous = Some(&source.type_name);
    let path = prefix.join("share").join(pkg).join("msg").join(format!("{short}.msg"));
    if normalize_source(read_bounded(&path, MAX_BUNDLE_BYTES)?)? != source.content {
      return None;
    }
    let deps = source_dependencies(&source.content, pkg)?;
    graph.extend(deps.iter().map(|to| Edge { from: source.type_name.clone(), to: to.clone() }));
    sources.insert(source.type_name.clone(), deps);
  }
  if graph != bundle.dependency_graph {
    return None;
  }
  // Require an acyclic, complete closure rooted at the requested message.
  fn visit<'a>(
    name: &'a str,
    sources: &'a BTreeMap<String, BTreeSet<String>>,
    visiting: &mut BTreeSet<&'a str>,
    complete: &mut BTreeSet<&'a str>,
  ) -> Option<()> {
    if complete.contains(name) {
      return Some(());
    }
    if !visiting.insert(name) {
      return None;
    }
    for dep in sources.get(name)? {
      visit(dep, sources, visiting, complete)?;
    }
    visiting.remove(name);
    complete.insert(name);
    Some(())
  }
  let mut complete = BTreeSet::new();
  visit(typ, &sources, &mut BTreeSet::new(), &mut complete)?;
  (complete.len() == sources.len()).then_some(())
}

fn mapped_file(addr: *const c_void) -> Option<PathBuf> {
  // SAFETY: dladdr accepts an address to identify; it does not dereference
  // the address. On success dli_fname is a loader-owned NUL-terminated string.
  let mut info = std::mem::MaybeUninit::<DlInfo>::uninit();
  if unsafe { dladdr(addr, info.as_mut_ptr()) } == 0 {
    return None;
  }
  let info = unsafe { info.assume_init() };
  if info.dli_fname.is_null() {
    return None;
  }
  let bytes = unsafe { CStr::from_ptr(info.dli_fname) }.to_bytes();
  let path = Path::new(std::ffi::OsStr::from_bytes(bytes)).canonicalize().ok()?;
  path.is_absolute().then_some(path)
}

fn same_mapping(addr: *const c_void, metadata: &Metadata, maps: &str) -> Option<()> {
  let address = addr as usize;
  let dev = metadata.dev();
  // Linux st_dev encoding, matching the major:minor in /proc/self/maps.
  let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
  let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
  for line in maps.lines() {
    let mut columns = line.split_whitespace();
    let (start, end) = columns.next()?.split_once('-')?;
    if !(usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?)
      .contains(&address)
    {
      continue;
    }
    let (m, n) = columns.nth(2)?.split_once(':')?;
    return (u64::from_str_radix(m, 16).ok()? == major
      && u64::from_str_radix(n, 16).ok()? == minor
      && columns.next()?.parse::<u64>().ok()? == metadata.ino())
    .then_some(());
  }
  None
}

fn artifact(
  addr: *const c_void,
  library: &str,
  prefix: &Path,
  claimed: &str,
  maps: &str,
) -> Option<()> {
  const MAX_LIB_BYTES: u64 = 64 * 1024 * 1024;
  let approved = prefix.join("lib").join(library).canonicalize().ok()?;
  if approved != mapped_file(addr)?
    || approved.parent()? != prefix.join("lib").canonicalize().ok()?
  {
    return None;
  }
  let file = File::open(approved).ok()?;
  let meta = file.metadata().ok()?;
  if !meta.is_file() || meta.len() > MAX_LIB_BYTES {
    return None;
  }
  same_mapping(addr, &meta, maps)?;
  let mut hash = Sha256::new();
  let count = io::copy(&mut file.take(MAX_LIB_BYTES + 1), &mut hash).ok()?;
  (count == meta.len() && format!("{:x}", hash.finalize()) == claimed).then_some(())
}

fn fastrtps_handle(support: MessageTypeSupport) -> Option<*const rosidl_message_type_support_t> {
  // SAFETY: message_type_support produced an ABI-matched static handle and
  // retains its library for process lifetime. This is ROS's own generic
  // dispatch callback. The returned Fast DDS handle is likewise static.
  let handle =
    unsafe { ((*support.handle).func?)(support.handle, c"rosidl_typesupport_fastrtps_c".as_ptr()) };
  let identifier = unsafe { handle.as_ref()? }.typesupport_identifier;
  if identifier.is_null()
    || unsafe { CStr::from_ptr(identifier) } != c"rosidl_typesupport_fastrtps_c"
  {
    return None;
  }
  Some(handle)
}

/// Returns the verified local deployment digest, independent of any client claim.
pub(super) fn topic_bundle_sha(type_name: &str) -> Option<String> {
  let dir = PathBuf::from(std::env::var_os("RCLWEBD_HUMBLE_SCHEMA_DIR")?);
  provisioned_topic_bundle_sha(type_name, &dir)
}

fn provisioned_topic_bundle_sha(type_name: &str, dir: &Path) -> Option<String> {
  let (pkg, kind, name) = parse_type_name(type_name)?;
  if kind != "msg" || !valid_segment(pkg) || !valid_segment(name) || type_name.len() > 256 {
    return None;
  }
  if !dir.is_absolute() {
    return None;
  }
  let stem = format!("{pkg}.msg.{name}");
  let bytes = read_bounded(&dir.join(format!("{stem}.bundle.json")), MAX_BUNDLE_BYTES)?;
  let receipt: Receipt =
    serde_json::from_slice(&read_bounded(&dir.join(format!("{stem}.native.json")), 4096)?).ok()?;
  let digest = sha(&bytes);
  if receipt.format != "rclweb-humble-native-topic-v1"
    || receipt.bundle_sha256 != digest
    || receipt.libraries.len() != 3
  {
    return None;
  }
  let support = message_type_support(type_name)?;
  let generator = support.create as *const c_void;
  let generic = support.handle.cast();
  let dds = fastrtps_handle(support)?.cast();
  let installed = mapped_file(generator)?;
  let prefix = installed.parent()?.parent()?;
  verify_bundle(&bytes, type_name, pkg, prefix)?;
  let maps =
    String::from_utf8(read_bounded(Path::new("/proc/self/maps"), MAX_BUNDLE_BYTES)?).ok()?;
  for (kind, addr) in
    [("generator_c", generator), ("typesupport_c", generic), ("typesupport_fastrtps_c", dds)]
  {
    let library = format!("lib{pkg}__rosidl_{kind}.so");
    artifact(addr, &library, prefix, receipt.libraries.get(&library)?, &maps)?;
  }
  // The manually resolved C destructor must belong to that same artifact too.
  if mapped_file(support.destroy as *const c_void)? != installed {
    return None;
  }
  Some(digest)
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;
  use std::fs;
  use std::time::{SystemTime, UNIX_EPOCH};

  #[test]
  fn receipt_must_bind_actual_loaded_humble_artifacts() {
    const TYP: &str = "std_msgs/msg/String";
    let support = message_type_support(TYP).expect("source the Humble ROS installation");
    let library = mapped_file(support.create as *const c_void).unwrap();
    let prefix = library.parent().unwrap().parent().unwrap();
    let source = prefix.join("share/std_msgs/msg/String.msg");
    let content = normalize_source(fs::read(source).unwrap()).unwrap();
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let tmp =
      std::env::temp_dir().join(format!("rclweb-native-test-{}-{nonce}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    struct Clean(PathBuf);
    impl Drop for Clean {
      fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
      }
    }
    let _clean = Clean(tmp.clone());
    let bundle = json!({
      "format": "rclweb-schema-bundle-v1",
      "generator_revision": "native-test",
      "root_type_name": TYP,
      "dependency_graph": [],
      "sources": [{"type_name":TYP, "encoding":"ROS2_INTERFACE_TEXT", "content":content}],
    });
    let dist = format!("{bundle}\n");
    let digest = sha(dist.as_bytes());
    fs::write(tmp.join("std_msgs.msg.String.bundle.json"), &dist).unwrap();
    assert_eq!(provisioned_topic_bundle_sha(TYP, &tmp), None, "bundle without a receipt");
    let mut libraries = BTreeMap::new();
    for kind in ["generator_c", "typesupport_c", "typesupport_fastrtps_c"] {
      let name = format!("libstd_msgs__rosidl_{kind}.so");
      libraries.insert(name.clone(), sha(&fs::read(prefix.join("lib").join(&name)).unwrap()));
    }
    let receipt_path = tmp.join("std_msgs.msg.String.native.json");
    let write_receipt = |libs: &BTreeMap<String, String>| {
      fs::write(
        &receipt_path,
        serde_json::to_vec(&json!({
          "format": "rclweb-humble-native-topic-v1",
          "bundle_sha256": digest,
          "libraries": libs,
        }))
        .unwrap(),
      )
      .unwrap();
    };
    write_receipt(&libraries);
    assert_eq!(
      provisioned_topic_bundle_sha(TYP, &tmp),
      Some(digest.clone()),
      "actual mapped files"
    );
    libraries.insert("libstd_msgs__rosidl_typesupport_fastrtps_c.so".into(), "0".repeat(64));
    write_receipt(&libraries);
    assert_eq!(provisioned_topic_bundle_sha(TYP, &tmp), None, "substituted native artifact digest");
  }
}
