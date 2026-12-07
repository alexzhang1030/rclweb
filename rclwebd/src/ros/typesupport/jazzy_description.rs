//! Data-only description read from the same Jazzy message typesupport used to attach.
use super::super::ffi::bindings::{
  rosidl_runtime_c__String as RosString,
  rosidl_runtime_c__type_description__IndividualTypeDescription as RosIndividual,
};
use super::{MessageTypeSupport, message_type_support, parse_type_name};
use serde::Serialize;
use std::slice;
use std::sync::Mutex;

const MAX_DESCRIPTION_BYTES: usize = 32 * 1024;
const MAX_REFERENCES: usize = 32;
const MAX_FIELDS: usize = 256;
// Generated Jazzy callbacks may populate referenced types on first use.
// Serialize calls through this verifier across native backend workers.
static DESCRIBE: Mutex<()> = Mutex::new(());

#[derive(Serialize)]
struct Description<'a> {
  type_description: Individual<'a>,
  referenced_type_descriptions: Vec<Individual<'a>>,
}

#[derive(Serialize)]
struct Individual<'a> {
  type_name: &'a str,
  fields: Vec<Field<'a>>,
}

#[derive(Serialize)]
struct Field<'a> {
  name: &'a str,
  #[serde(rename = "type")]
  type_: FieldType<'a>,
  default_value: &'a str,
}

#[derive(Serialize)]
struct FieldType<'a> {
  type_id: u8,
  capacity: u64,
  string_capacity: u64,
  nested_type_name: &'a str,
}

fn is_segment(name: &str) -> bool {
  name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_message(name: &str) -> bool {
  name.len() <= 256
    && parse_type_name(name)
      .is_some_and(|(pkg, kind, ty)| kind == "msg" && is_segment(pkg) && is_segment(ty))
}

unsafe fn native_string(value: &RosString, max: usize) -> Option<&str> {
  if value.size == 0 {
    return Some("");
  }
  if value.size > max || value.size > value.capacity || value.data.is_null() {
    return None;
  }
  // SAFETY: the caller supplies a ROSIDL static string, whose data and size
  // describe a live native allocation. Access is bounded and excludes the NUL.
  let bytes = unsafe { slice::from_raw_parts(value.data.cast::<u8>(), value.size) };
  if bytes.contains(&0) {
    return None;
  }
  std::str::from_utf8(bytes).ok()
}

unsafe fn native_slice<T>(
  ptr: *const T,
  len: usize,
  capacity: usize,
  max: usize,
) -> Option<&'static [T]> {
  if len == 0 {
    return Some(&[]);
  }
  if len > max || len > capacity || ptr.is_null() || !ptr.is_aligned() {
    return None;
  }
  // SAFETY: caller supplies a process-lifetime ROSIDL description sequence.
  Some(unsafe { slice::from_raw_parts(ptr, len) })
}

unsafe fn individual(
  value: &'static RosIndividual,
  fields_left: &mut usize,
) -> Option<Individual<'static>> {
  // SAFETY: both fields are covered by the static ROSIDL description.
  let type_name = unsafe { native_string(&value.type_name, 256)? };
  if !is_message(type_name) {
    return None;
  }
  let seq = &value.fields;
  let fields = unsafe { native_slice(seq.data, seq.size, seq.capacity, *fields_left)? };
  *fields_left -= fields.len();
  let mut out = Vec::with_capacity(fields.len());
  for field in fields {
    let name = unsafe { native_string(&field.name, 128)? };
    let nested = unsafe { native_string(&field.type_.nested_type_name, 256)? };
    if !is_segment(name) || (!nested.is_empty() && !is_message(nested)) {
      return None;
    }
    out.push(Field {
      name,
      type_: FieldType {
        type_id: field.type_.type_id,
        capacity: field.type_.capacity,
        string_capacity: field.type_.string_capacity,
        nested_type_name: nested,
      },
      default_value: unsafe { native_string(&field.default_value, 1024)? },
    });
  }
  Some(Individual { type_name, fields: out })
}

pub(super) fn rihs_for_support(support: MessageTypeSupport) -> Option<String> {
  // SAFETY: support's type support handle and callback belong to a retained
  // native ROSIDL library and point to immutable process-lifetime data.
  let hash = unsafe { ((*support.handle).get_type_hash_func?)(support.handle).as_ref()? };
  if hash.version != 1 || hash.value.iter().all(|&byte| byte == 0) {
    return None;
  }
  const HEX: &[u8; 16] = b"0123456789abcdef";
  let mut rihs = String::with_capacity(71);
  rihs.push_str("RIHS01_");
  for byte in hash.value {
    rihs.push(char::from(HEX[usize::from(byte >> 4)]));
    rihs.push(char::from(HEX[usize::from(byte & 0xf)]));
  }
  Some(rihs)
}

pub(super) fn topic_description_rihs(type_name: &str) -> Option<(String, Vec<u8>)> {
  if !is_message(type_name) {
    return None;
  }
  let support = message_type_support(type_name)?;
  let rihs = rihs_for_support(support)?;
  let _native_describe = DESCRIBE.lock().ok()?;
  // SAFETY: the callback belongs to the same native library as the RIHS
  // callback, and returns a ROSIDL generated process-lifetime description.
  let desc = unsafe { ((*support.handle).get_type_description_func?)(support.handle).as_ref()? };
  let mut fields_left = MAX_FIELDS;
  let root = unsafe { individual(&desc.type_description, &mut fields_left)? };
  if root.type_name != type_name {
    return None;
  }
  let seq = &desc.referenced_type_descriptions;
  let refs = unsafe { native_slice(seq.data, seq.size, seq.capacity, MAX_REFERENCES)? };
  let refs = refs
    .iter()
    .map(|value| unsafe { individual(value, &mut fields_left) })
    .collect::<Option<Vec<_>>>()?;
  let bytes =
    serde_json::to_vec(&Description { type_description: root, referenced_type_descriptions: refs })
      .ok()?;
  (bytes.len() <= MAX_DESCRIPTION_BYTES).then_some((rihs, bytes))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn actual_native_description_and_rihs_match() {
    // The same native graph/type support, not a file supplied by the caller.
    const TYPE: &str = "std_msgs/msg/Header";
    let (hash, desc) = topic_description_rihs(TYPE).expect("load Jazzy Header native description");
    assert_eq!(super::super::topic_rihs(TYPE).as_deref(), Some(hash.as_str()));
    let json: serde_json::Value = serde_json::from_slice(&desc).unwrap();
    assert_eq!(json["type_description"]["type_name"], TYPE);
    assert_eq!(
      json["type_description"]["fields"][0]["type"]["nested_type_name"],
      "builtin_interfaces/msg/Time"
    );
    assert_eq!(json["referenced_type_descriptions"][0]["type_name"], "builtin_interfaces/msg/Time");
    assert!(topic_description_rihs("std_msgs/srv/Empty").is_none());
    assert!(topic_description_rihs("std_msgs/msg/does_not_exist").is_none());
  }

  #[test]
  fn external_fixture_description_matches_rosidl_build_output_when_available() {
    let Some(overlay) = std::env::var_os("RCLWEB_TEST_EXTERNAL_ROS_OVERLAY") else {
      return;
    };
    let path =
      std::path::PathBuf::from(overlay).join("share/rclweb_external_fixture/msg/Envelope.json");
    let expected: serde_json::Value =
      serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let (hash, desc) = topic_description_rihs("rclweb_external_fixture/msg/Envelope")
      .expect("load the externally built Envelope");
    let actual: serde_json::Value = serde_json::from_slice(&desc).unwrap();
    assert_eq!(actual, expected["type_description_msg"]);
    let hashes = expected["type_hashes"].as_array().unwrap();
    assert!(hashes.iter().any(|entry| {
      entry["type_name"] == "rclweb_external_fixture/msg/Envelope"
        && entry["hash_string"] == hash.as_str()
    }));
  }
}
